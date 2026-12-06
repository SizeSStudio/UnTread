// Everything the hub says goes through here: written first, delivered after (§底3.3, 03 「outbox 和出口组」).
// Delivery only through a channel plugin found by id (R3); nothing in this file knows a channel's API. Each row has
// an idem_key the plugin must treat as idempotent, which is what makes recover() (sending → queued) safe.
import type { Db, Row } from "./db/db.ts";
import { channelsConf } from "./config/load.ts";
import { redact } from "./tools/redact.ts";
import { log } from "./log.ts";
import { channel as channelOf } from "./channels/registry.ts";
import type { OutboxRow, RegisteredChannel, SendResult } from "./channels/types.ts";
import { assertLoud, isImportRow, outsideQuiet } from "./import/quiet.ts";
import { recordTrace, type TraceCategory } from "./audit/traces.ts";

// One shape for rows and results, one registry (03 「channels」): both live with the channel contract.
export type { ChannelCaps, OutboxRow, SendResult } from "./channels/types.ts";
/** What the outbox needs from a plugin: id, caps, send(). */
export type OutChannel = RegisteredChannel;

/**
 * The built-in `client` outlet: clients read the row through their own views (`messages`, approvals), so delivering
 * is writing it down. Push decides separately whether a device is told (03 push).
 */
export function clientChannel(db: Db): OutChannel {
  return {
    id: "client", caps: { cards: true, streaming: true },
    async send(o) {
      if (o.kind === "text") {
        const lane = o.lane ?? null;
        const domain = lane
          ? (db.one<{ domain: string }>("SELECT domain FROM threads WHERE lane = ?", lane)?.domain
            ?? (lane === "console:main" || lane === "feishu:dm:owner" ? "personal" : "work"))
          : "work";
        db.run(`INSERT OR IGNORE INTO messages(id, surface, chat_id, thread_id, sender_id, sender_kind, ts, text, domain, lane)
                VALUES (?, 'client', ?, ?, 'sbot', 'bot', ?, ?, ?, ?)`,
          `outbox:${o.id}`, (o.target.chat as string | undefined) ?? null, (o.target.thread as string | undefined) ?? null, Date.now(), o.payload, domain, lane);
      }
      return { ok: true, msg_id: `outbox:${o.id}` };
    },
  };
}

// ───────── writing rows ─────────

export interface Enqueue {
  channel: string; target: Record<string, unknown>; payload: string; kind?: "text" | "card"; lane?: string | null; run_id?: string | null;
  approval_id?: number | null; as_identity?: "bot" | "user"; send_by?: number | null; idem_key?: string; card_id?: string | null;
}

let kickOutbox: () => void = () => {};
/** The running Outbox registers itself, so a new row goes out now instead of on the next 5 s tick. */
export function setOutboxKick(fn: () => void) { kickOutbox = fn; }
/** Wake the running Outbox after an in-place re-queue (safe no-op when outbox is not started). */
export function triggerOutbox() {
  try { kickOutbox(); } catch { /* the interval picks it up */ }
}

/** One row. A given idem_key is written at most once: the second call returns the first row's id. */
export function enqueue(db: Db, o: Enqueue): number {
  assertLoud("outbox", o.run_id, o.lane, o.idem_key);   // `sbot import` never writes a row (import/quiet.ts)
  // after the caller's transaction commits (a microtask runs once the synchronous tx is over)
  queueMicrotask(() => { try { kickOutbox(); } catch { /* the interval picks it up */ } });
  return db.tx(() => {
    if (o.idem_key) {
      const hit = db.one<{ id: number }>("SELECT id FROM outbox WHERE idem_key = ?", o.idem_key);
      if (hit) return hit.id;
    }
    const id = Number(db.run(
      `INSERT INTO outbox(approval_id, run_id, lane, channel, kind, card_id, as_identity, target_json, payload, idem_key, send_by, ts)
       VALUES (?,?,?,?,?,?,?,?,?,?,?,?)`,
      o.approval_id ?? null, o.run_id || null, o.lane ?? null, o.channel, o.kind ?? "text", o.card_id ?? null, o.as_identity ?? "bot",
      // text leaves the process: redacted here too, whoever wrote it (03 tools); cards are redacted by cardOf
      JSON.stringify(o.target), (o.kind ?? "text") === "text" ? redact(o.payload) : o.payload, o.idem_key ?? null, o.send_by ?? null, Date.now(),
    ).lastInsertRowid);
    if (!o.idem_key) db.run("UPDATE outbox SET idem_key = ? WHERE id = ?", `sbot-ob-${id}`, id);
    return id;
  });
}

export type OutletGroup = "main" | "admin";

/** `client` | `<channel>` | `<channel>:<target…>` (config schema) → channel id and the target the plugin resolves. */
export function parseOutlet(entry: string): { channel: string; to?: string } {
  const i = entry.indexOf(":");
  return i < 0 ? { channel: entry } : { channel: entry.slice(0, i), to: entry.slice(i + 1) };
}

/**
 * Send to an outlet group (R3): one row per configured outlet. Outlets whose channel has no plugin running are skipped
 * (logged), `client` always gets its row. `cardsOnly` keeps outlets whose channel can show cards (approval cards).
 */
export function toOutlet(db: Db, group: OutletGroup, payload: string, o: { kind?: "text" | "card"; lane?: string; run_id?: string; idem?: string; send_by?: number; cardsOnly?: boolean; noClient?: boolean } = {}): number[] {
  const entries = channelsConf().outlets[group] ?? [];
  const ids: number[] = [];
  for (const e of entries) {
    const { channel, to } = parseOutlet(e);
    if (channel === "client" && o.noClient) continue;
    const p = channel === "client" ? undefined : channelOf(channel);
    if (channel !== "client" && !p) {
      log("outbox", "outlet has no channel running, skipped", { group, outlet: e });
      const apprCard = o.idem ? /^approval:(\d+):card/.exec(o.idem) : null;
      const pushRef = o.idem ? /^push:(\d+)/.exec(o.idem) : null;
      const traceId = apprCard ? `approval:${apprCard[1]}` : pushRef ? `push:${pushRef[1]}` : `push:outlet:${group}:${Date.now()}`;
      recordTrace(db, {
        trace_id: traceId,
        category: apprCard ? "approval" : "push",
        actor: channel,
        stage: "route",
        status: "blocked",
        summary: `出口组「${group}」跳过未运行通道 ${e}`,
        blocker_reason: `channels.yaml 出口组「${group}」指向 ${e}，但通道插件「${channel}」未运行或未配置`,
        action_hint: "settings:connectors",
        refs: apprCard ? [`approval:${apprCard[1]}`] : [],
        detail: { group, outlet: e, channel },
      });
      continue;
    }
    if (o.cardsOnly && p && !p.caps.cards) continue;
    ids.push(enqueue(db, {
      channel, target: { outlet: group, ...(to ? { to } : {}), surface: channel === "client" ? "client" : `${channel}:${to ?? ""}` },
      payload, kind: o.kind, lane: o.lane ?? `outlet:${group}`, run_id: o.run_id, send_by: o.send_by,
      idem_key: o.idem ? `${o.idem}:${e}` : undefined,
    }));
  }
  return ids;
}

// ───────── delivery ─────────

const MAX_ATTEMPTS = 4;
const backoff = (attempts: number) => 2 ** attempts * 5_000;   // 10 s, 20 s, 40 s
/** how often a row parked as awaiting_auth asks its plugin again; the plugin caches its own probe (feishu: 10 s) */
export const AUTH_RECHECK_MS = 30_000;

/** `awaiting_auth:<code>: …` (channels/types.ts SendResult) → the code; null for any other error */
export function awaitAuthCode(error: string | null | undefined): string | null {
  const m = /^awaiting_auth:([a-z_]{1,40})(?::|$)/.exec(String(error ?? ""));
  return m ? m[1]! : null;
}

const rowOf = (r: Row): OutboxRow => ({
  id: Number(r.id), approval_id: (r.approval_id as number | null) ?? null, run_id: (r.run_id as string | null) ?? null,
  lane: (r.lane as string | null) ?? null, channel: String(r.channel), kind: r.kind === "card" ? "card" : "text",
  card_id: (r.card_id as string | null) ?? null, as_identity: r.as_identity === "user" ? "user" : "bot",
  target: JSON.parse(String(r.target_json || "{}")), payload: String(r.payload), idem_key: String(r.idem_key),
  send_by: (r.send_by as number | null) ?? null, attempts: Number(r.attempts),
});

/** awaiting_auth is not final: listeners hear it once, when a row is first parked (not on every recheck) */
export type Settled = (row: OutboxRow, status: "sent" | "failed" | "unknown" | "expired" | "unrouted" | "awaiting_auth", detail?: string) => void;

function traceTargetOf(row: OutboxRow): { traceId: string; category: TraceCategory; stage: string; approvalId?: number } {
  if (row.approval_id != null) {
    return { traceId: `approval:${row.approval_id}`, category: "approval", stage: "deliver", approvalId: row.approval_id };
  }
  const apprCard = /^approval:(\d+):card/.exec(row.idem_key);
  if (apprCard) {
    return { traceId: `approval:${apprCard[1]}`, category: "approval", stage: "card_deliver", approvalId: Number(apprCard[1]) };
  }
  const pushHit = /^push:(\d+)/.exec(row.idem_key);
  if (pushHit) {
    return { traceId: `push:${pushHit[1]}`, category: "push", stage: "deliver" };
  }
  return { traceId: `push:outbox:${row.id}`, category: "push", stage: "deliver" };
}

function deliveryBlocker(row: OutboxRow, err: string): { blocker: string; hint: string } {
  const to = typeof row.target.to === "string" ? row.target.to : "";
  if (/no chat for target/i.test(err)) {
    if (to === "chat:admin") {
      return {
        blocker: "channels.yaml 未配置 feishu.admin_chat，且尚未建立用户飞书私聊会话，无法投递管理群卡片或通知",
        hint: "settings:config:channels.yaml",
      };
    }
    if (to === "chat:workbench") {
      return {
        blocker: "channels.yaml 未配置 feishu.workbench_chat，无法投递工作台消息",
        hint: "settings:config:channels.yaml",
      };
    }
    if (to === "dm") {
      return {
        blocker: "尚未记录用户飞书私聊会话（请先在飞书向机器人发一句消息），无法投递私聊",
        hint: "settings:connectors",
      };
    }
    return {
      blocker: `发件目标缺少会话 chat_id（${err}）`,
      hint: "settings:config:channels.yaml",
    };
  }
  if (/feishu bot identity is not configured/i.test(err)) {
    return {
      blocker: "飞书机器人凭证（FEISHU_APP_ID / FEISHU_APP_SECRET）未配置，无法发信",
      hint: "settings:connectors",
    };
  }
  return {
    blocker: `${row.channel} 发信失败：${err}`,
    hint: "settings:connectors",
  };
}

export const DEFAULT_SEND_TIMEOUT_MS = 30_000;

export interface OutboxOpts {
  /** Bounded timeout for a single ch.send(row) call in ms (default: DEFAULT_SEND_TIMEOUT_MS). */
  sendTimeoutMs?: number;
}

interface ChannelLane {
  promise: Promise<void> | null;
  again: boolean;
}

export class Outbox {
  readonly db: Db;
  readonly #client: OutChannel;
  readonly #sendTimeoutMs: number;
  #lanes = new Map<string, ChannelLane>();
  #started = false;
  #stopped = false;
  #timer: ReturnType<typeof setInterval> | undefined;
  #settled: Settled[] = [];

  constructor(db: Db, opts: OutboxOpts = {}) {
    this.db = db;
    this.#client = clientChannel(db);
    this.#sendTimeoutMs = opts.sendTimeoutMs ?? DEFAULT_SEND_TIMEOUT_MS;
  }

  onSettled(fn: Settled) { this.#settled.push(fn); }

  /** After a crash a row may sit in `sending`; it goes again with the same idem_key, so the plugin drops a repeat. */
  recover(): number {
    return Number(this.db.run("UPDATE outbox SET status = 'queued' WHERE status = 'sending'").changes);
  }

  start(everyMs = 5_000) {
    this.#stopped = false;
    this.#started = true;
    const n = this.recover();
    if (n) log("outbox", "requeued rows left in sending", { n });
    this.#timer = setInterval(() => this.kick(), everyMs);
    this.#timer.unref?.();
    setOutboxKick(() => this.kick());
    this.kick();
  }
  stop() {
    if (this.#timer) clearInterval(this.#timer);
    this.#timer = undefined;
    this.#started = false;
    this.#stopped = true;
    setOutboxKick(() => {});
  }

  #dueChannels(now = Date.now()): string[] {
    const rows = this.db.all<{ channel: string }>(
      "SELECT DISTINCT channel FROM outbox WHERE status IN ('queued', 'awaiting_auth') AND COALESCE(next_try, 0) <= ? ORDER BY CASE WHEN channel = 'client' THEN 0 ELSE 1 END, channel",
      now,
    );
    return rows.map((r) => r.channel);
  }

  #kickChannel(channel: string) {
    if (this.#stopped) return;
    let lane = this.#lanes.get(channel);
    if (!lane) {
      lane = { promise: null, again: false };
      this.#lanes.set(channel, lane);
    }
    if (lane.promise) {
      lane.again = true;
      return;
    }
    const p = outsideQuiet(() => (async () => {
      try {
        do {
          lane!.again = false;
          await this.#drainChannelOnce(channel);
        } while (lane!.again && !this.#stopped);
      } catch (e) {
        lane!.again = false;
        log("outbox", "drain error", { channel, err: String((e as Error)?.message ?? e).slice(0, 200) });
      } finally {
        lane!.promise = null;
        if (!lane!.again) this.#lanes.delete(channel);
      }
    })());
    lane.promise = p;
  }

  kick() {
    if (this.#stopped) return;
    let channels: string[];
    try {
      channels = this.#dueChannels();
    } catch (e) {
      log("outbox", "kick query failed", { err: String((e as Error)?.message ?? e).slice(0, 200) });
      return;
    }
    for (const ch of channels) this.#kickChannel(ch);
  }

  /** Waits until all in-flight channel drains (and any requested follow-ups) are over. Tests and shutdown. */
  async idle() {
    while (true) {
      const active = [...this.#lanes.values()]
        .map((l) => l.promise)
        .filter((p): p is Promise<void> => p !== null);
      if (!active.length) return;
      await Promise.allSettled(active);
    }
  }

  /**
   * Drain due rows across channels concurrently (each channel keeps strict FIFO order, so a slow external
   * channel never head-of-line blocks `client` or another channel). Pass `channel` to drain a single channel.
   */
  async drain(channel?: string) {
    const channels = channel ? [channel] : this.#dueChannels();
    if (!channels.length) return;
    await Promise.all(channels.map((ch) => this.#drainChannelLocked(ch)));
  }

  #drainChannelLocked(channel: string): Promise<void> {
    let lane = this.#lanes.get(channel);
    if (!lane) {
      lane = { promise: null, again: false };
      this.#lanes.set(channel, lane);
    }
    if (lane.promise) {
      lane.again = true;
      return lane.promise;
    }
    const p = (async () => {
      try {
        await this.#drainChannelOnce(channel);
      } finally {
        lane!.promise = null;
        const rerun = lane!.again;
        lane!.again = false;
        if (!rerun) this.#lanes.delete(channel);
        else if (!this.#stopped && this.#started) this.#kickChannel(channel);
        else this.#lanes.delete(channel);
      }
    })();
    lane.promise = p;
    return p;
  }

  async #drainChannelOnce(channel: string) {
    const rows = this.db.all(
      "SELECT * FROM outbox WHERE channel = ? AND status IN ('queued', 'awaiting_auth') AND COALESCE(next_try, 0) <= ? ORDER BY id LIMIT 50",
      channel,
      Date.now(),
    );
    for (const r of rows) await this.#one(rowOf(r), r.status === "awaiting_auth", Number(r.ts ?? 0));
  }

  async #sendWithTimeout(ch: OutChannel, row: OutboxRow): Promise<SendResult> {
    const ms = this.#sendTimeoutMs;
    if (!(ms > 0 && Number.isFinite(ms))) return ch.send(row);
    let timer: ReturnType<typeof setTimeout> | undefined;
    let p: Promise<SendResult>;
    try {
      p = Promise.resolve(ch.send(row));
    } catch (e) {
      return { ok: false, error: String((e as Error)?.message ?? e), retry: true };
    }
    // Avoid unhandled rejection if the timeout wins and the underlying plugin rejects later.
    p.catch(() => {});
    try {
      return await Promise.race([
        p,
        new Promise<SendResult>((resolve) => {
          timer = setTimeout(() => {
            resolve({ ok: false, error: `channel "${row.channel}" send timeout after ${ms}ms`, retry: true });
          }, ms);
          timer.unref?.();
        }),
      ]);
    } finally {
      if (timer !== undefined) clearTimeout(timer);
    }
  }

  #settle(row: OutboxRow, status: Parameters<Settled>[1], detail?: string) {
    if (row.approval_id != null) this.db.run("UPDATE approvals SET result = ? WHERE id = ?", status, row.approval_id);
    for (const fn of this.#settled) { try { fn(row, status, detail); } catch { /* listeners never stop delivery */ } }
  }

  /** parked = the row sits in awaiting_auth: it is asked again without going through `sending` (no status churn) */
  async #one(row: OutboxRow, parked = false, rowTs = 0) {
    const db = this.db;
    const t0 = Date.now();
    const expectedStatus = parked ? "awaiting_auth" : "queued";
    const inflightStatus = parked ? "awaiting_auth" : "sending";
    const { traceId, category, stage, approvalId } = traceTargetOf(row);
    const baseRefs = [`outbox:${row.id}`, ...(approvalId != null ? [`approval:${approvalId}`] : [])];
    if (row.send_by && row.send_by < Date.now()) {
      const changed = Number(db.run(
        "UPDATE outbox SET status = 'expired' WHERE id = ? AND status = ? AND COALESCE(ts, 0) = ?",
        row.id, expectedStatus, rowTs,
      ).changes);
      if (!changed) return;
      log("outbox", "expired before sending", { id: row.id });
      recordTrace(db, {
        trace_id: traceId,
        category,
        actor: row.channel,
        stage,
        status: "failed",
        summary: `${row.kind === "card" ? "卡片" : "消息"}发送前已过期`,
        blocker_reason: "发件箱消息已超过有效期（send_by），未发出",
        refs: baseRefs,
      });
      return this.#settle(row, "expired");
    }
    // the channel-send choke point: a row carrying the import's label is failed, never sent (import/quiet.ts)
    if (isImportRow(row.run_id, row.lane, row.idem_key)) {
      const changed = Number(db.run(
        "UPDATE outbox SET status = 'failed', error = 'system@import never sends' WHERE id = ? AND status = ? AND COALESCE(ts, 0) = ?",
        row.id, expectedStatus, rowTs,
      ).changes);
      if (!changed) return;
      log("outbox", "row from system@import failed, not sent", { id: row.id });
      recordTrace(db, {
        trace_id: traceId,
        category,
        actor: row.channel,
        stage,
        status: "blocked",
        summary: "导入静默守卫拦截外发",
        blocker_reason: "system@import 导入期间禁止对外发信",
        refs: baseRefs,
      });
      return this.#settle(row, "failed", "system@import never sends");
    }
    const ch = row.channel === "client" ? this.#client : channelOf(row.channel);
    if (!ch) {
      const changed = Number(db.run(
        "UPDATE outbox SET status = 'unrouted', error = ? WHERE id = ? AND status = ? AND COALESCE(ts, 0) = ?",
        `no channel plugin "${row.channel}"`, row.id, expectedStatus, rowTs,
      ).changes);
      if (!changed) return;
      log("outbox", "no plugin for channel", { id: row.id, channel: row.channel });
      recordTrace(db, {
        trace_id: traceId,
        category,
        actor: row.channel,
        stage,
        status: "blocked",
        summary: `发信阻塞：未找到渠道插件 ${row.channel}`,
        blocker_reason: `未找到运行中的渠道插件「${row.channel}」，消息无法投递`,
        action_hint: "settings:connectors",
        refs: baseRefs,
      });
      return this.#settle(row, "unrouted");
    }
    // a parked row keeps its status while asked again, so a recheck every 30 s doesn't emit approval events; after a
    // crash mid-send it is asked again with the same idem_key, as recover() does for `sending`
    const claimed = parked
      ? Number(db.run("UPDATE outbox SET attempts = attempts + 1 WHERE id = ? AND status = 'awaiting_auth' AND COALESCE(ts, 0) = ?", row.id, rowTs).changes)
      : Number(db.run("UPDATE outbox SET status = 'sending', attempts = attempts + 1 WHERE id = ? AND status = 'queued' AND COALESCE(ts, 0) = ?", row.id, rowTs).changes);
    if (!claimed) return;
    let res: SendResult;
    try { res = await this.#sendWithTimeout(ch, row); } catch (e) { res = { ok: false, error: String((e as Error)?.message ?? e), retry: true }; }
    const elapsed = Date.now() - t0;
    const attempts = row.attempts + 1;
    if (res.ok) {
      const updated = Number(db.run(
        "UPDATE outbox SET status = 'sent', sent_msg_id = ?, error = NULL WHERE id = ? AND status = ? AND COALESCE(ts, 0) = ?",
        res.msg_id ?? null, row.id, inflightStatus, rowTs,
      ).changes);
      if (!updated) {
        log("outbox", "stale send result ignored after concurrent state change", { id: row.id, channel: row.channel, expected: inflightStatus });
        return;
      }
      const isPendingCard = stage === "card_deliver" && approvalId != null
        && db.one<{ status: string }>("SELECT status FROM approvals WHERE id = ?", approvalId)?.status === "pending";
      recordTrace(db, {
        trace_id: traceId,
        category,
        actor: row.channel,
        stage,
        status: isPendingCard ? "queued" : "done",
        summary: isPendingCard
          ? `审批卡片已投递至 ${row.channel}${res.shadow ? "（影子模式）" : ""}，等待用户确认`
          : `${row.kind === "card" ? "卡片" : "消息"}已经 ${row.channel}${res.shadow ? "（影子模式）" : ""} 送达`,
        ...(isPendingCard ? { blocker_reason: `审批 #${approvalId} 卡片已投递至 ${row.channel}，等待用户决定` } : {}),
        duration_ms: elapsed,
        refs: [...baseRefs, ...(res.msg_id ? [res.msg_id] : [])],
        detail: { channel: row.channel, kind: row.kind, as_identity: row.as_identity, shadow: !!res.shadow, ...(parked ? { resumed_after_auth: true } : {}) },
      });
      return this.#settle(row, "sent");
    }
    const err = res.error.slice(0, 500);
    if (res.await_auth) {
      // nothing went out: the attempt doesn't count, the row waits for authorisation and is asked again later
      const next = Date.now() + AUTH_RECHECK_MS;
      if (parked) {
        db.run(
          "UPDATE outbox SET attempts = ?, next_try = ?, error = ? WHERE id = ? AND status = 'awaiting_auth' AND COALESCE(ts, 0) = ?",
          row.attempts, next, err, row.id, rowTs,
        );
        return;
      }
      const updated = Number(db.run(
        "UPDATE outbox SET status = 'awaiting_auth', attempts = ?, next_try = ?, error = ? WHERE id = ? AND status = 'sending' AND COALESCE(ts, 0) = ?",
        row.attempts, next, err, row.id, rowTs,
      ).changes);
      if (!updated) return;
      log("outbox", "send waits for authorisation", { id: row.id, code: awaitAuthCode(err) });
      recordTrace(db, {
        trace_id: traceId,
        category,
        actor: row.channel,
        stage,
        status: "blocked",
        summary: `${row.channel} 发信身份未授权，已留置等授权，授权后自动发出`,
        blocker_reason: `发信身份当前不可用（${awaitAuthCode(err) ?? "auth"}），未发出；授权恢复后按原幂等键自动续发一次`,
        action_hint: "settings:connectors",
        duration_ms: elapsed,
        refs: baseRefs,
        detail: { channel: row.channel, kind: row.kind, as_identity: row.as_identity, code: awaitAuthCode(err) },
      });
      return this.#settle(row, "awaiting_auth", err);
    }
    const { blocker, hint } = deliveryBlocker(row, err);
    if (res.unknown) {   // §底3.3: it may have gone out; sending again could say it twice
      const updated = Number(db.run(
        "UPDATE outbox SET status = 'unknown', error = ? WHERE id = ? AND status = ? AND COALESCE(ts, 0) = ?",
        err, row.id, inflightStatus, rowTs,
      ).changes);
      if (!updated) {
        log("outbox", "stale unknown result ignored after concurrent state change", { id: row.id, channel: row.channel, expected: inflightStatus });
        return;
      }
      log("outbox", "send result unknown, not retried", { id: row.id });
      recordTrace(db, {
        trace_id: traceId,
        category,
        actor: row.channel,
        stage,
        status: "failed",
        summary: `${row.channel} 发信回执不明，为防重复已停止重试`,
        blocker_reason: `发信结果未知（可能已发出，为防重复未重试）：${err}`,
        action_hint: hint,
        duration_ms: elapsed,
        refs: baseRefs,
      });
      return this.#settle(row, "unknown", err);
    }
    const final = res.retry === false || attempts >= MAX_ATTEMPTS;
    const updated = Number(db.run(
      "UPDATE outbox SET status = ?, error = ?, next_try = ? WHERE id = ? AND status = ? AND COALESCE(ts, 0) = ?",
      final ? "failed" : "queued", err, final ? null : Date.now() + backoff(attempts), row.id, inflightStatus, rowTs,
    ).changes);
    if (!updated) {
      log("outbox", "stale failure result ignored after concurrent state change", { id: row.id, channel: row.channel, expected: inflightStatus });
      return;
    }
    log("outbox", final ? "send failed for good" : "send failed, will retry", { id: row.id, attempts });
    recordTrace(db, {
      trace_id: traceId,
      category,
      actor: row.channel,
      stage,
      status: final ? (/no chat for target|not configured/i.test(err) ? "blocked" : "failed") : "queued",
      summary: final
        ? `${row.channel} ${row.kind === "card" ? "卡片" : "消息"}投递失败（第 ${attempts} 次）`
        : `${row.channel} 投递失败，排期第 ${attempts + 1} 次重试`,
      blocker_reason: blocker,
      action_hint: hint,
      duration_ms: elapsed,
      refs: baseRefs,
      detail: { channel: row.channel, kind: row.kind, attempts, final },
    });
    if (final) this.#settle(row, "failed", err);
  }
}
