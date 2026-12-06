// S3 外发卡可信: a batch of approved sends has one summary ("已发 1，卡住 2" and why) and one 「全部重试」 that only
// re-queues approved cards that are not out and may be retried. Nothing is approved here; pending, unknown (may have
// gone out) and expired cards are never touched. Fictional ids, names and text only.
import { test } from "node:test";
import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import type { Req } from "../../protocol/frames.ts";
import { ApprovalsDeliveryRes } from "../../protocol/api/read.ts";
import { ApprovalsRetryStuckRes } from "../../protocol/api/write.ts";
import { openDb, type Db } from "../src/db/db.ts";
import { setDb } from "../src/db/ambient.ts";
import { clearChannels, registerChannel } from "../src/channels/registry.ts";
import { createApi, type Api, type DispatchCaller } from "../src/api/index.ts";
import { ensureMainThread } from "../src/api/writes.ts";
import { Outbox } from "../src/outbox.ts";
import { decide, deliverySummary, retryStuck, submitApproval, type ApprovalSpec } from "../src/approvals.ts";
import { fakeChannel, w1dHome } from "./w1d-helpers.ts";

const PHONE = "e".repeat(64);
const CLIENT: DispatchCaller = { device_id: PHONE, role: "client" };
const STRANGER: DispatchCaller = { device_id: "f".repeat(64), role: "client" };

let seq = 0;
const req = (method: Req["method"], path: string, o: { body?: unknown; query?: Record<string, string> } = {}): Req => ({
  t: "req", id: ++seq, method, path, ...(o.body !== undefined ? { body: o.body } : {}), ...(o.query ? { query: o.query } : {}),
  ...(method === "GET" ? {} : { client_op_id: `op_${randomBytes(8).toString("hex")}` }),
});

const SPEC = (n: number): ApprovalSpec => ({
  kind: "send", title: `回复 · 演示项目群 ${n}`, draft: `演示正文 ${n}`, channel: "feishu", as_identity: "user", origin_lane: "triage",
  target: { channel: "feishu", chat_id: "oc_demo_chat01", message_id: `om_demo_${n}`, in_thread: false, surface: "feishu:group" },
  context: { chat_name: "演示项目群", sender_name: "林演示" },
});

interface Ctx { db: Db; api: Api; outbox: Outbox; sent: () => number[]; done: () => void }

async function setup(tag: string): Promise<Ctx> {
  clearChannels();
  const home = await w1dHome(tag);
  const db = openDb(home.db);
  setDb(db);
  ensureMainThread(db);
  db.run("INSERT INTO devices(id, role, name, public_key, created_at) VALUES (?, 'client', 'phone', ?, ?)", PHONE, Buffer.alloc(32, 5), Date.now());
  const ch = fakeChannel("feishu", (row) => ({ ok: true, msg_id: `om_ok_${row.id}` }));
  registerChannel(ch);
  const outbox = new Outbox(db);
  const api = createApi({ db, blobs: home.blobs, hubSha: () => "testsha", pump: { batch: 7, beatMs: 0 } });
  return {
    db, api, outbox,
    sent: () => ch.sent.filter((r) => r.approval_id != null).map((r) => r.approval_id!),
    done: () => { outbox.stop(); clearChannels(); setDb(undefined); db.close(); },
  };
}

/** five approved cards in five delivery states, plus one still pending */
function batch(db: Db) {
  const ids = [1, 2, 3, 4, 5].map((n) => submitApproval(db, SPEC(n)));
  for (const id of ids) decide(db, id, { decision: "approve", by: { kind: "device", device_id: PHONE } });
  const [sent, failed, waiting, unknown, expired] = ids as [number, number, number, number, number];
  const set = (id: number, status: string, error: string | null) => db.run("UPDATE outbox SET status = ?, error = ? WHERE approval_id = ?", status, error, id);
  set(sent, "sent", null);
  set(failed, "failed", "lark-cli im +messages-send failed: socket hang up");
  set(waiting, "awaiting_auth", "awaiting_auth:user_auth_missing: no user identity in lark-cli auth status");
  set(unknown, "unknown", "timeout after send");
  set(expired, "expired", null);
  const pending = submitApproval(db, SPEC(6));
  return { ids, sent, failed, waiting, unknown, expired, pending };
}

test("GET /api/v1/approvals/delivery: sent / stuck / retryable for the batch, with grouped reasons", async () => {
  const ctx = await setup("batch-summary");
  try {
    const { db, api } = ctx;
    const b = batch(db);
    const r = await api.dispatch(req("GET", "/api/v1/approvals/delivery", { query: { ids: [...b.ids, b.pending].join(",") } }), CLIENT);
    assert.equal(r.status, 200);
    const s = ApprovalsDeliveryRes.parse(r.body);
    assert.equal(s.sent, 1);
    assert.equal(s.in_flight, 0);
    assert.equal(s.stuck, 4);
    assert.equal(s.retryable, 2, "failed and awaiting_auth; unknown may have gone out, expired is past send_by");
    assert.equal(s.items.length, 5, "the pending card is not part of a delivery batch");
    const waiting = s.items.find((i) => i.approval_id === String(b.waiting))!;
    assert.equal(waiting.status, "awaiting_auth");
    assert.equal(waiting.action_hint, "settings:connectors");
    assert.ok(s.reasons.some((g) => g.reason_code === "user_auth_missing" && /个人身份未授权/.test(g.reason) && g.count === 1));
    assert.equal(s.reasons.reduce((n, g) => n + g.count, 0), s.stuck);

    // without ids: the cards approved in the last 24 h
    assert.equal(deliverySummary(db).items.length, 5);
    assert.equal(deliverySummary(db, { since: Date.now() + 60_000 }).items.length, 0);
    // bad ids (including comma-only / empty ?ids=,,,) are refused with 400; omitted ids stays 200
    assert.equal((await api.dispatch(req("GET", "/api/v1/approvals/delivery", { query: { ids: "1,x" } }), CLIENT)).status, 400);
    assert.equal((await api.dispatch(req("GET", "/api/v1/approvals/delivery", { query: { ids: ",,," } }), CLIENT)).status, 400);
    assert.equal((await api.dispatch(req("GET", "/api/v1/approvals/delivery", { query: { ids: "" } }), CLIENT)).status, 400);
    assert.equal((await api.dispatch(req("GET", "/api/v1/approvals/delivery"), CLIENT)).status, 200);
  } finally {
    ctx.done();
  }
});

test("POST /api/v1/approvals/retry-stuck: only approved, not-out, retryable cards; each sent once", async () => {
  const ctx = await setup("batch-retry");
  try {
    const { db, api, outbox } = ctx;
    const b = batch(db);
    const status = (id: number) => db.one<{ status: string }>("SELECT status FROM outbox WHERE approval_id = ?", id)?.status;

    // not me: refused, nothing changes
    const no = await api.dispatch(req("POST", "/api/v1/approvals/retry-stuck", { body: { ids: b.ids.map(String) } }), STRANGER);
    assert.notEqual(no.status, 200);
    assert.equal(status(b.failed), "failed");

    const r = await api.dispatch(req("POST", "/api/v1/approvals/retry-stuck", { body: { ids: [...b.ids, b.pending].map(String) } }), CLIENT);
    assert.equal(r.status, 200);
    const res = ApprovalsRetryStuckRes.parse(r.body);
    assert.deepEqual(res.retried.sort(), [String(b.failed), String(b.waiting)].sort());
    assert.deepEqual(res.skipped.map((x) => x.id).sort(), [String(b.unknown), String(b.expired)].sort());
    assert.match(res.skipped.find((x) => x.id === String(b.unknown))!.error, /可能已发出/);
    assert.equal(res.summary.in_flight, 2);

    // the pending card is still pending and has no outbox row; unknown / expired / sent untouched
    assert.equal(db.one<{ status: string }>("SELECT status FROM approvals WHERE id = ?", b.pending)!.status, "pending");
    assert.equal(status(b.pending), undefined);
    assert.equal(status(b.unknown), "unknown");
    assert.equal(status(b.expired), "expired");
    assert.equal(status(b.sent), "sent");

    await outbox.drain();
    assert.deepEqual(ctx.sent().sort(), [b.failed, b.waiting].sort());
    assert.equal(status(b.failed), "sent");
    assert.equal(status(b.waiting), "sent");

    // a second 全部重试 has nothing left to take and sends nothing more
    const again = retryStuck(db, { by: { kind: "device", device_id: PHONE }, ids: b.ids });
    assert.ok(again.ok);
    assert.equal(again.ok && again.retried.length, 0);
    await outbox.drain();
    assert.equal(ctx.sent().length, 2);
    const after = deliverySummary(db, { ids: b.ids });
    assert.equal(after.sent, 3);
    assert.equal(after.retryable, 0);
  } finally {
    ctx.done();
  }
});
