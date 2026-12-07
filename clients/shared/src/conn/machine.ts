// The connection state machine (07 「连接」): WS → Noise NK → auth or pair → meta → bootstrap → stream, and back
// round after a drop. Plain TS with every platform piece injected (socket, signer, timers), so the same code runs on
// Android, in Electron's renderer and under node --test against the hub's real dispatcher.
//
//   unpaired ─start(pair)─▶ connecting ─open─▶ handshake ─msg2─▶ auth ─res(meta)─▶ sync ─res(stream)─▶ live
//        ▲                        ▲                                                              │
//        └── auth_failed          └──── retry / waiting_hub (4404) ◀── close / error / timeout ◀─┘
//
// - Close codes (06 「关闭码」): 4401 auth / 4410 removed → stop, pair again (with a new key: a key the hub has seen
//   can't pair twice); 4426 version → "update the app"; 4404 hub offline → «等主上线» with the same backoff; anything
//   else (network, 4400 protocol, relay limits) → retry with backoff.
// - After a drop, `after` is the store's cursor: the newest `ev.seq` / `beat.seq` (02), so nothing is skipped and a
//   replayed `ev` is dropped by seq. A `reset` frame clears the store and bootstraps again on the same connection.
// - Pending requests fail on a drop. Writes carry `client_op_id` (conn/writes.ts keeps them and sends them again with
//   the same id once this is live again).
import { finishInitiator, startInitiator, type Transport } from "../../../../protocol/noise/channel.ts";
import { encodeFrame, parseFrame, type Frame, type Req, type Res } from "../../../../protocol/frames.ts";
import { PROTOCOL } from "../../../../protocol/version.ts";
import { CLOSE_HUB_OFFLINE } from "../../../../protocol/envelope.ts";
import { MetaRes } from "../../../../protocol/api/meta.ts";
import { BootstrapRes, StreamRes } from "../../../../protocol/api/stream.ts";
import { b64u, CLOSE_AUTH, CLOSE_REMOVED, CLOSE_VERSION, deviceIdOf, fromB64u, type PairCode } from "../../../../protocol/pair.ts";
import { peerUrl } from "./pairCode.ts";
import type { Store } from "../store/store.ts";
import { Backoff } from "./backoff.ts";

/** What the browser / RN WebSocket gives; tests pass a fake. */
export interface SocketLike {
  binaryType: string;
  send(data: Uint8Array): void;
  close(code?: number, reason?: string): void;
  onopen: (() => void) | null;
  onmessage: ((e: { data: unknown }) => void) | null;
  onclose: ((e: { code: number; reason: string }) => void) | null;
  onerror: ((e: unknown) => void) | null;
}

export type SigPurpose = "auth" | "pair";
const CHALLENGE_BYTES = 32;

/** The device key, wherever it lives (Keystore, Electron main). Strings are base64url. */
export interface Signer {
  publicKey(): Promise<string>;
  sign(handshakeHash: string, challenge: string, purpose: SigPurpose): Promise<string>;
}

/** What is kept after pairing (07: the only connection data written to disk, in the platform's own store). */
export type Pairing = { hub_pk: string; relay: string; device_id: string; role: "client" | "node" };
export type PairRequest = { code: PairCode; name: string; platform: string };

export type ConnState =
  | { s: "idle" }
  | { s: "connecting"; pairing: boolean }
  | { s: "handshake" }
  | { s: "auth" }
  | { s: "sync" }
  | { s: "live" }
  | { s: "retry"; at: number; why: string }
  | { s: "waiting_hub"; at: number }
  /** the hub refused this device (bad signature, unknown) or removed it: pair again */
  | { s: "auth_failed"; why: "refused" | "removed" }
  | { s: "pair_failed"; why: string }
  /** the hub needs a newer protocol than this app speaks; null = it said so by closing (4426) */
  | { s: "upgrade"; min: number | null }
  | { s: "stopped" };

export interface ConnDeps {
  openSocket(url: string): SocketLike;
  signer: Signer;
  store: Store;
  /** persist the pairing once the hub accepted the pair frame (its first `res` proves it) */
  onPaired?(p: Pairing): void | Promise<void>;
  setTimeout?: (fn: () => void, ms: number) => unknown;
  clearTimeout?: (t: unknown) => void;
  now?: () => number;
  /** handshake + auth + meta must finish within this (the relay itself gives the hub 10 s for message 2) */
  setupTimeoutMs?: number;
  /** live-connection watchdog: fail & reconnect if no inbound frame arrives within this window while live (0 disables) */
  beatTimeoutMs?: number;
  /** per-request timeout for Connection.request / #req (0 disables; setup/sync frames use setupTimeoutMs instead) */
  requestTimeoutMs?: number;
  /** while live, probe with GET /api/v1/meta on resumeForeground() if silent for at least this long */
  foregroundProbeStaleMs?: number;
  /** timeout for the foreground liveness probe before dropping the zombie socket and reconnecting immediately */
  foregroundProbeTimeoutMs?: number;
  /** while connecting/handshake/auth/sync, abort and reconnect immediately on resumeForeground() after this duration */
  foregroundStuckSetupMs?: number;
}

type Pending = { resolve: (r: Res) => void; reject: (e: Error) => void; timer: unknown };
export type ReqOpts = { query?: Record<string, string>; body?: unknown; client_op_id?: string; timeoutMs?: number };

export type HubMeta = { hub_sha: string; protocol: { current: number; min: number } };

export class Connection {
  state: ConnState = { s: "idle" };
  meta: HubMeta | null = null;
  readonly #d: Required<Omit<ConnDeps, "onPaired">> & Pick<ConnDeps, "onPaired">;
  readonly #backoff = new Backoff();
  #subs = new Set<(s: ConnState) => void>();
  #metaSubs = new Set<(m: HubMeta | null) => void>();
  #target: { pairing: Pairing } | { pair: PairRequest } | null = null;
  #sock: SocketLike | null = null;
  #transport: Transport | null = null;
  #hs: ReturnType<typeof startInitiator>["hs"] | null = null;
  #nextId = 1;
  #pending = new Map<number, Pending>();
  #timer: unknown = null;
  #setupTimer: unknown = null;
  #syncTimer: unknown = null;
  #beatTimer: unknown = null;
  #probeTimer: unknown = null;
  #probing = false;
  #probeReqId: number | null = null;
  #lastRecvAt = 0;
  #stateEnteredAt = 0;
  #needsBootstrap = false;
  #expanded = new Set<string>();
  #gen = 0; // bumps per socket, so a late callback from an old socket does nothing
  #syncGen = 0; // bumps per #sync / reset / #dropSocket, so stale sync responses are dropped

  constructor(d: ConnDeps) {
    this.#d = {
      setTimeout: (fn, ms) => globalThis.setTimeout(fn, ms),
      clearTimeout: (t) => globalThis.clearTimeout(t as ReturnType<typeof setTimeout>),
      now: Date.now,
      setupTimeoutMs: 15_000,
      beatTimeoutMs: 35_000,
      requestTimeoutMs: 30_000,
      foregroundProbeStaleMs: 3_000,
      foregroundProbeTimeoutMs: 3_500,
      foregroundStuckSetupMs: 5_000,
      ...d,
    };
    this.#stateEnteredAt = this.#d.now();
  }

  subscribe(fn: (s: ConnState) => void): () => void { this.#subs.add(fn); return () => this.#subs.delete(fn); }
  subscribeMeta(fn: (m: HubMeta | null) => void): () => void { this.#metaSubs.add(fn); return () => this.#metaSubs.delete(fn); }

  /** Connect with a stored pairing, or pair with a fresh code. Replaces whatever was running. */
  start(target: { pairing: Pairing } | { pair: PairRequest }): void {
    this.#teardown();
    this.#target = target;
    this.#backoff.reset();
    this.#connect();
  }

  stop(): void { this.#teardown(); this.#target = null; this.#needsBootstrap = false; this.#setMeta(null); this.#set({ s: "stopped" }); }

  /** Skip the wait (a "retry now" button), resetting backoff so any immediate failure starts from the shortest wait. */
  retryNow(): void {
    if (this.state.s === "retry" || this.state.s === "waiting_hub") {
      this.#backoff.reset();
      this.#clearTimer();
      this.#connect();
    }
  }

  /**
   * Recover immediately when the app/page returns to foreground or regains network connectivity:
   * - retry / waiting_hub: reset backoff and reconnect now;
   * - connecting / handshake / auth / sync: reset backoff and rebuild if stuck in the current stage;
   * - live: probe stale sockets with a short-timeout GET /api/v1/meta (deduplicated) and reconnect with zero wait on failure.
   */
  resumeForeground(): void {
    const s = this.state.s;
    if (s === "retry" || s === "waiting_hub") {
      this.retryNow();
      return;
    }
    if (s === "connecting" || s === "handshake" || s === "auth" || s === "sync") {
      const stuckMs = this.#d.foregroundStuckSetupMs;
      if (stuckMs > 0 && Number.isFinite(stuckMs) && this.#d.now() - this.#stateEnteredAt >= stuckMs) {
        this.#reconnectNow();
      }
      return;
    }
    if (s === "live") {
      if (this.#probing) return;
      if (this.#d.now() - this.#lastRecvAt < this.#d.foregroundProbeStaleMs) return;
      this.#startForegroundProbe();
    }
  }

  get live(): boolean { return this.state.s === "live"; }

  request(method: Req["method"], path: string, opts: ReqOpts = {}): Promise<Res> {
    if (!this.#transport || (this.state.s !== "live" && this.state.s !== "sync")) return Promise.reject(new Error("not connected"));
    return this.#req(method, path, opts);
  }

  /** Tool items stream only to connections that expanded them (02); remembered so a reconnect re-expands. */
  async expand(item: string): Promise<void> {
    this.#expanded.add(item);
    if (this.live) await this.#req("POST", "/api/v1/stream/expand", { body: { item } }).catch(() => {});
  }
  async collapse(item: string): Promise<void> {
    this.#expanded.delete(item);
    if (this.live) await this.#req("POST", "/api/v1/stream/collapse", { body: { item } }).catch(() => {});
  }

  // ── the steps ─────────────────────────────────────────────────────────────────────────────────────────────
  #connect(): void {
    const t = this.#target;
    if (!t) return;
    const hubPk = "pairing" in t ? t.pairing.hub_pk : t.pair.code.hub_pk;
    const relay = "pairing" in t ? t.pairing.relay : t.pair.code.relay;
    const gen = ++this.#gen;
    this.#set({ s: "connecting", pairing: "pair" in t });
    let sock: SocketLike;
    try { sock = this.#d.openSocket(peerUrl(relay, hubPk)); } catch (e) { this.#afterLoss(`open: ${String(e)}`); return; }
    this.#sock = sock;
    sock.binaryType = "arraybuffer";
    this.#setupTimer = this.#d.setTimeout(() => this.#fail(gen, "setup timed out"), this.#d.setupTimeoutMs);
    sock.onopen = () => {
      if (gen !== this.#gen) return;
      try {
        const { hs, message } = startInitiator(fromB64u(hubPk), { v: PROTOCOL.current, role: "client", purpose: "pair" in t ? "pair" : "auth" });
        this.#hs = hs;
        this.#set({ s: "handshake" });
        sock.send(message);
      } catch (e) { this.#fail(gen, `handshake: ${String(e)}`); }
    };
    sock.onmessage = (e) => { if (gen === this.#gen) void this.#onMessage(gen, toBytes(e.data)); };
    sock.onerror = () => {}; // onclose follows and carries the code
    sock.onclose = (e) => { if (gen === this.#gen) this.#onClose(e.code, e.reason); };
  }

  async #onMessage(gen: number, bytes: Uint8Array | null): Promise<void> {
    try {
      if (!bytes) throw new Error("text message on a binary channel");
      if (this.#hs) return await this.#onHubHello(gen, bytes);
      if (!this.#transport) throw new Error("data before handshake");
      const whole = this.#transport.open(bytes);
      if (!whole) {
        if (this.state.s === "live") {
          this.#lastRecvAt = this.#d.now();
          this.#armBeatTimer(gen);
        }
        return;
      }
      const f = parseFrame(new TextDecoder("utf-8", { fatal: true }).decode(whole));
      if (f) this.#onFrame(gen, f);
    } catch (e) {
      this.#fail(gen, `protocol: ${e instanceof Error ? e.message : String(e)}`);
    }
  }

  async #onHubHello(gen: number, msg2: Uint8Array): Promise<void> {
    const t = this.#target!;
    const { transport, hello } = finishInitiator(this.#hs!, msg2);
    this.#hs = null;
    this.#transport = transport;
    // the hub may say its own minimum here (02 「版本」); meta below says it for sure
    const min = (hello as { min?: unknown }).min;
    if (typeof min === "number" && min > PROTOCOL.current) return this.#upgrade(gen, min);
    const challenge = fromB64u(hello.challenge);
    if (challenge.length !== CHALLENGE_BYTES) throw new Error("bad challenge");
    const hash = b64u(transport.handshakeHash);
    this.#set({ s: "auth" });
    if ("pairing" in t) {
      const sig = await this.#d.signer.sign(hash, hello.challenge, "auth");
      if (gen !== this.#gen) return;
      this.#send({ t: "auth", device_id: t.pairing.device_id, sig });
    } else {
      const public_key = await this.#d.signer.publicKey();
      const sig = await this.#d.signer.sign(hash, hello.challenge, "pair");
      if (gen !== this.#gen) return;
      const p = t.pair;
      this.#send({ t: "pair", secret: p.code.secret, public_key, name: p.name.slice(0, 100), platform: p.platform.slice(0, 40), sig });
    }
    // auth/pair has no reply of its own: the first `res` on this channel is the proof (a failure is a CLOSE "auth")
    const meta = await this.#req("GET", "/api/v1/meta", { timeoutMs: 0 });
    if (gen !== this.#gen) return;
    if (meta.status !== 200) throw new Error(`meta ${meta.status}`);
    const m = MetaRes.parse(meta.body);
    this.#setMeta({ hub_sha: m.hub_sha, protocol: { current: m.protocol.current, min: m.protocol.min } });
    if (m.protocol.min > PROTOCOL.current) return this.#upgrade(gen, m.protocol.min);
    if ("pair" in t) {
      const public_key = await this.#d.signer.publicKey();
      const pairing: Pairing = { hub_pk: t.pair.code.hub_pk, relay: t.pair.code.relay, device_id: deviceIdOf(fromB64u(public_key)), role: t.pair.code.role };
      await this.#d.onPaired?.(pairing);
      if (gen !== this.#gen) return;
      this.#target = { pairing }; // a later reconnect authenticates; the pairing secret is spent
    }
    this.#d.clearTimeout(this.#setupTimer);
    this.#setupTimer = null;
    this.#set({ s: "sync" });
    const syncGen = ++this.#syncGen;
    await this.#sync(gen, !this.#d.store.loaded || this.#needsBootstrap, syncGen);
  }

  /** bootstrap (when the store is empty or a reset requires resync) → stream { after } → live */
  async #sync(gen: number, bootstrap: boolean, syncGen: number): Promise<void> {
    this.#armSyncTimer(gen);
    const store = this.#d.store;
    if (bootstrap) {
      const b = await this.#req("POST", "/api/v1/bootstrap", { body: {}, timeoutMs: 0 });
      if (gen !== this.#gen || syncGen !== this.#syncGen) return;
      if (b.status !== 200) throw new Error(`bootstrap ${b.status}`);
      store.bootstrap(BootstrapRes.parse(b.body));
      this.#needsBootstrap = false;
    }
    const s = await this.#req("POST", "/api/v1/stream", { body: { after: store.seq }, timeoutMs: 0 });
    if (gen !== this.#gen || syncGen !== this.#syncGen) return;
    if (s.status !== 200) throw new Error(`stream ${s.status}`);
    if (StreamRes.parse(s.body).reset) return; // a `reset` frame follows; #onFrame bootstraps again (keep #syncTimer armed)
    this.#clearSyncTimer();
    this.#backoff.reset();
    this.#lastRecvAt = this.#d.now();
    this.#set({ s: "live" });
    this.#armBeatTimer(gen);
    for (const item of this.#expanded) void this.#req("POST", "/api/v1/stream/expand", { body: { item } }).catch(() => {});
  }

  #onFrame(gen: number, f: Frame): void {
    const store = this.#d.store;
    this.#lastRecvAt = this.#d.now();
    if (this.state.s === "live" && f.t !== "reset") this.#armBeatTimer(gen);
    switch (f.t) {
      case "res": {
        if (f.id === this.#probeReqId) this.#clearProbeTimer();
        const p = this.#pending.get(f.id);
        if (p) {
          if (p.timer !== null) { this.#d.clearTimeout(p.timer); p.timer = null; }
          this.#pending.delete(f.id);
          p.resolve(f);
        }
        return;
      }
      case "ev": store.ev(f); return;
      case "delta": store.delta(f); return;
      case "snapshot": store.snapshot(f); return;
      case "beat": store.beat(f.seq); return;
      case "reset": {
        // Double-buffer: keep current rows visible until the fresh bootstrap swaps them atomically.
        this.#clearBeatTimer();
        this.#clearProbe();
        this.#needsBootstrap = true;
        this.#set({ s: "sync" });
        const syncGen = ++this.#syncGen;
        void this.#sync(gen, true, syncGen).catch((e) => {
          if (gen === this.#gen && syncGen === this.#syncGen) this.#fail(gen, `resync: ${String(e)}`);
        });
        return;
      }
      default:
        return; // auth / pair / req / cancel from the hub mean nothing to a client in W2
    }
  }

  #onClose(code: number, reason: string): void {
    const was = this.state.s;
    const wasProbing = this.#probing;
    this.#dropSocket();
    if (!this.#target) return;
    if (code === CLOSE_AUTH || code === CLOSE_REMOVED) {
      if ("pair" in this.#target) return this.#set({ s: "pair_failed", why: "hub refused the code (used, expired, or not this hub)" });
      return this.#set({ s: "auth_failed", why: code === CLOSE_REMOVED ? "removed" : "refused" });
    }
    if (code === CLOSE_VERSION) return this.#upgradeNow(null);
    if (code === CLOSE_HUB_OFFLINE) return this.#schedule("waiting_hub", "hub offline");
    if (wasProbing) {
      this.#backoff.reset();
      this.#connect();
      return;
    }
    this.#afterLoss(`closed ${code}${reason ? ` ${reason}` : ""} in ${was}`);
  }

  #upgrade(gen: number, min: number): void {
    if (gen !== this.#gen) return;
    this.#upgradeNow(min);
  }

  #upgradeNow(min: number | null): void {
    const target = this.#target;
    this.#teardown();
    this.#target = target;
    this.#set({ s: "upgrade", min });
  }

  /** a protocol error on this socket: close it and retry later */
  #fail(gen: number, why: string): void {
    if (gen !== this.#gen) return;
    this.#dropSocket();
    this.#afterLoss(why);
  }

  /** the socket is gone (already dropped): decide between retrying and giving up */
  #afterLoss(why: string): void {
    if (!this.#target) return;
    if ("pair" in this.#target && this.state.s !== "connecting") {
      // a pairing code is single-use: once it went out, retrying with it can only fail
      if (this.state.s === "auth" || this.state.s === "sync") return this.#set({ s: "pair_failed", why });
    }
    this.#schedule("retry", why);
  }

  #schedule(kind: "retry" | "waiting_hub", why: string): void {
    const ms = this.#backoff.next();
    const at = this.#d.now() + ms;
    this.#set(kind === "retry" ? { s: "retry", at, why } : { s: "waiting_hub", at });
    this.#clearTimer();
    this.#timer = this.#d.setTimeout(() => { this.#timer = null; this.#connect(); }, ms);
  }

  // ── plumbing ──────────────────────────────────────────────────────────────────────────────────────────────
  #req(method: Req["method"], path: string, opts: ReqOpts = {}): Promise<Res> {
    const id = this.#nextId++;
    const timeoutMs = opts.timeoutMs ?? this.#d.requestTimeoutMs;
    return new Promise<Res>((resolve, reject) => {
      const entry: Pending = { resolve, reject, timer: null };
      this.#pending.set(id, entry);
      if (timeoutMs > 0 && Number.isFinite(timeoutMs)) {
        entry.timer = this.#d.setTimeout(() => {
          if (this.#pending.get(id) !== entry) return;
          this.#pending.delete(id);
          entry.timer = null;
          reject(new Error(`request timeout: ${method} ${path}`));
        }, timeoutMs);
      }
      try {
        this.#send({
          t: "req", id, method, path, ...(opts.query ? { query: opts.query } : {}), ...(opts.body !== undefined ? { body: opts.body } : {}),
          ...(opts.client_op_id ? { client_op_id: opts.client_op_id } : {}),
        });
      } catch (e) {
        if (entry.timer !== null) { this.#d.clearTimeout(entry.timer); entry.timer = null; }
        this.#pending.delete(id);
        reject(e instanceof Error ? e : new Error(String(e)));
      }
    });
  }

  #send(f: Frame): void {
    const sock = this.#sock, tr = this.#transport;
    if (!sock || !tr) throw new Error("not connected");
    for (const piece of tr.seal(new TextEncoder().encode(encodeFrame(f)))) sock.send(piece);
  }

  #startForegroundProbe(): void {
    if (this.#probing || this.state.s !== "live" || !this.#transport) return;
    const gen = this.#gen;
    const probeId = this.#nextId;
    this.#probing = true;
    this.#probeReqId = probeId;
    const timeoutMs = this.#d.foregroundProbeTimeoutMs;
    if (timeoutMs > 0 && Number.isFinite(timeoutMs)) {
      this.#probeTimer = this.#d.setTimeout(() => {
        this.#probeTimer = null;
        if (gen !== this.#gen || !this.#probing || this.state.s !== "live") return;
        this.#clearProbe();
        this.#reconnectNow();
      }, timeoutMs);
    }
    void this.#req("GET", "/api/v1/meta", { timeoutMs: 0 }).then(
      (res) => {
        if (gen !== this.#gen || !this.#probing) return;
        this.#clearProbe();
        if (res.status !== 200) this.#reconnectNow();
      },
      () => {
        if (gen !== this.#gen || !this.#probing) return;
        this.#clearProbe();
        this.#reconnectNow();
      },
    );
  }

  #reconnectNow(): void {
    if (!this.#target) return;
    this.#teardown();
    this.#backoff.reset();
    this.#connect();
  }

  #dropSocket(): void {
    this.#d.clearTimeout(this.#setupTimer);
    this.#setupTimer = null;
    this.#clearSyncTimer();
    this.#clearBeatTimer();
    this.#clearProbe();
    this.#lastRecvAt = 0;
    this.#syncGen++;
    const sock = this.#sock;
    this.#sock = null;
    this.#transport?.destroy();
    this.#transport = null;
    this.#hs = null;
    this.#gen++;
    for (const p of this.#pending.values()) {
      if (p.timer !== null) { this.#d.clearTimeout(p.timer); p.timer = null; }
      p.reject(new Error("disconnected"));
    }
    this.#pending.clear();
    this.#nextId = 1;
    if (sock) {
      sock.onopen = sock.onmessage = sock.onerror = null;
      sock.onclose = null;
      try { sock.close(1000, "bye"); } catch { /* already closed */ }
    }
  }

  #teardown(): void { this.#clearTimer(); this.#dropSocket(); }
  #clearTimer(): void { if (this.#timer !== null) { this.#d.clearTimeout(this.#timer); this.#timer = null; } }
  #clearSyncTimer(): void { if (this.#syncTimer !== null) { this.#d.clearTimeout(this.#syncTimer); this.#syncTimer = null; } }
  #clearBeatTimer(): void { if (this.#beatTimer !== null) { this.#d.clearTimeout(this.#beatTimer); this.#beatTimer = null; } }
  #clearProbeTimer(): void { if (this.#probeTimer !== null) { this.#d.clearTimeout(this.#probeTimer); this.#probeTimer = null; } }
  #clearProbe(): void { this.#clearProbeTimer(); this.#probing = false; this.#probeReqId = null; }
  #armSyncTimer(gen: number): void {
    this.#clearSyncTimer();
    this.#syncTimer = this.#d.setTimeout(() => {
      this.#syncTimer = null;
      this.#fail(gen, "sync timeout");
    }, this.#d.setupTimeoutMs);
  }
  #armBeatTimer(gen: number): void {
    this.#clearBeatTimer();
    const ms = this.#d.beatTimeoutMs;
    if (!(ms > 0 && Number.isFinite(ms))) return;
    this.#beatTimer = this.#d.setTimeout(() => {
      this.#beatTimer = null;
      this.#fail(gen, "beat timeout");
    }, ms);
  }

  #set(s: ConnState): void {
    this.state = s;
    this.#stateEnteredAt = this.#d.now();
    for (const fn of this.#subs) fn(s);
  }

  #setMeta(m: HubMeta | null): void {
    this.meta = m;
    for (const fn of this.#metaSubs) fn(m);
  }
}

/** device_id of a base64url public key (06: hex sha256 of the 32 raw bytes). */
export const deviceIdOfKey = (publicKeyB64u: string): string => deviceIdOf(fromB64u(publicKeyB64u));

function toBytes(data: unknown): Uint8Array | null {
  if (data instanceof Uint8Array) return data;
  if (data instanceof ArrayBuffer) return new Uint8Array(data);
  if (ArrayBuffer.isView(data)) return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
  return null;
}
