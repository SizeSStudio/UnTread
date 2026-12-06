// #125 / US-24: controlled outbox re-queue (`POST /api/v1/approvals/:id/retry`), delivery failure active receipts
// with 4-layer anti-loop guards, bootstrap retention of undelivered sends, and settleFromApprovals delivery guard.
// Fictional ids, names, and links only.
import { test } from "node:test";
import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import type { Req } from "../../protocol/frames.ts";
import { ApprovalRes, Conflict } from "../../protocol/api/write.ts";
import { openDb, type Db } from "../src/db/db.ts";
import { setDb } from "../src/db/ambient.ts";
import { clearChannels, registerChannel, unregisterChannel } from "../src/channels/registry.ts";
import { OWNER_DM_KEY } from "../src/channels/feishu/state.ts";
import { FeishuChannel } from "../src/channels/feishu/plugin.ts";
import type { Lark } from "../src/channels/feishu/user.ts";
import { createApi, type Api, type DispatchCaller } from "../src/api/index.ts";
import { ensureMainThread } from "../src/api/writes.ts";
import { Outbox } from "../src/outbox.ts";
import {
  decide,
  handleApprovalDeliverySettled,
  humanizeDeliveryError,
  submitApproval,
  type ApprovalSpec,
} from "../src/approvals.ts";
import { settleFromApprovals } from "../src/ledgers/events.ts";
import { fakeChannel, w1dHome } from "./w1d-helpers.ts";

const PHONE = "e".repeat(64);
const UNPAIRED = "f".repeat(64);
const CLIENT: DispatchCaller = { device_id: PHONE, role: "client" };
const NODE: DispatchCaller = { device_id: "b".repeat(64), role: "node" };
const STRANGER: DispatchCaller = { device_id: UNPAIRED, role: "client" };

let seq = 0;
const opId = () => `op_${randomBytes(8).toString("hex")}`;
const req = (method: Req["method"], path: string, body?: unknown, client_op_id: string | undefined = opId()): Req =>
  ({ t: "req", id: ++seq, method, path, ...(body !== undefined ? { body } : {}), ...(client_op_id ? { client_op_id } : {}) });

interface Ctx {
  db: Db;
  api: Api;
  outbox: Outbox;
  home: Awaited<ReturnType<typeof w1dHome>>;
  done: () => void;
}

async function setup(tag: string, ch?: ReturnType<typeof fakeChannel>): Promise<Ctx> {
  clearChannels();
  const home = await w1dHome(tag);
  const db = openDb(home.db);
  setDb(db);
  ensureMainThread(db);
  db.run(
    "INSERT INTO devices(id, role, name, public_key, created_at) VALUES (?, 'client', 'phone', ?, ?), (?, 'node', 'mac', ?, ?)",
    PHONE, Buffer.alloc(32, 5), Date.now(), NODE.device_id, Buffer.alloc(32, 6), Date.now(),
  );
  if (ch) registerChannel(ch);
  const outbox = new Outbox(db);
  outbox.onSettled((row, st, detail) => handleApprovalDeliverySettled(db, home.blobs, row, st, detail));
  const api = createApi({ db, blobs: home.blobs, hubSha: () => "testsha", pump: { batch: 7, beatMs: 0 } });
  return {
    db, api, outbox, home,
    done: () => {
      outbox.stop();
      clearChannels();
      setDb(undefined);
      db.close();
    },
  };
}

const SEND_SPEC = (over: Partial<ApprovalSpec> = {}): ApprovalSpec => ({
  kind: "send",
  title: "回复 · 虚构项目群",
  draft: "周五下午三点同步最终方案。",
  channel: "feishu",
  as_identity: "user",
  origin_lane: "triage",
  target: { channel: "feishu", chat_id: "oc_fakechat01", message_id: "om_fake_01", in_thread: false, surface: "feishu:group" },
  context: { chat_name: "虚构项目群", sender_name: "张三", trigger_text: "方案什么时候发？", link: "https://example.invalid/msg/om_fake_01" },
  trigger: { chat: "oc_fakechat01", msg_id: "om_fake_01", ts: 1000 },
  ...over,
});

test("POST /api/v1/approvals/:id/retry: full state admission matrix, in-place outbox reset, and action_traces", async () => {
  let shouldFail = true;
  const feishu = fakeChannel("feishu", (row) => {
    if (row.kind === "card") return { ok: true, msg_id: "om_card_01" };
    if (shouldFail) return { ok: false, error: "code 99991672 lack of permission", retry: false };
    return { ok: true, msg_id: "om_sent_01" };
  });
  const ctx = await setup("retry-matrix", feishu);
  try {
    const { db, api, outbox } = ctx;

    // 1. approved + failed -> 200 in-place re-queue (preserves outbox.id & idem_key, text untouched)
    const id1 = submitApproval(db, SEND_SPEC());
    const d1 = decide(db, id1, { decision: "approve", by: { kind: "device", device_id: PHONE } });
    assert.equal(d1.ok, true);
    await outbox.drain();

    const obBefore = db.one<{ id: number; status: string; idem_key: string; payload: string; attempts: number }>(
      "SELECT id, status, idem_key, payload, attempts FROM outbox WHERE approval_id = ?", id1,
    )!;
    assert.equal(obBefore.status, "failed");
    assert.equal(obBefore.attempts, 1);

    const retryRes = await api.dispatch(req("POST", `/api/v1/approvals/${id1}/retry`, {}), CLIENT);
    assert.equal(retryRes.status, 200);
    const parsedOk = ApprovalRes.parse(retryRes.body);
    assert.equal(parsedOk.approval.delivery?.status, "queued");
    assert.equal(parsedOk.approval.final_text, "周五下午三点同步最终方案。");

    const obAfter = db.one<{ id: number; status: string; idem_key: string; payload: string; attempts: number; error: string | null }>(
      "SELECT id, status, idem_key, payload, attempts, error FROM outbox WHERE approval_id = ?", id1,
    )!;
    assert.equal(obAfter.id, obBefore.id, "must update outbox row in-place, never insert a second row");
    assert.equal(obAfter.idem_key, obBefore.idem_key, "must keep original idem_key");
    assert.equal(obAfter.status, "queued");
    assert.equal(obAfter.attempts, 0);
    assert.equal(obAfter.error, null);
    assert.equal(obAfter.payload, "周五下午三点同步最终方案。");

    const retryTrace = db.one<{ stage: string; status: string }>(
      "SELECT stage, status FROM action_traces WHERE trace_id = ? AND stage = 'retry' ORDER BY id DESC LIMIT 1",
      `approval:${id1}`,
    );
    assert.deepEqual({ ...retryTrace }, { stage: "retry", status: "queued" });

    // queued -> 409
    const rQueued = await api.dispatch(req("POST", `/api/v1/approvals/${id1}/retry`, {}), CLIENT);
    assert.equal(rQueued.status, 409);
    assert.equal(Conflict.parse(rQueued.body).approval?.delivery?.status, "queued");

    // sending -> 409
    db.run("UPDATE outbox SET status = 'sending' WHERE id = ?", obBefore.id);
    const rSending = await api.dispatch(req("POST", `/api/v1/approvals/${id1}/retry`, {}), CLIENT);
    assert.equal(rSending.status, 409);

    // unknown -> 409 (§底3.3 hard refusal + blocked action_trace)
    db.run("UPDATE outbox SET status = 'unknown', error = 'timeout after post' WHERE id = ?", obBefore.id);
    const rUnknown = await api.dispatch(req("POST", `/api/v1/approvals/${id1}/retry`, {}), CLIENT);
    assert.equal(rUnknown.status, 409);
    const unknownConflict = Conflict.parse(rUnknown.body);
    assert.equal(unknownConflict.approval?.delivery?.status, "unknown");
    assert.match(unknownConflict.error, /回执不明/);
    const blockedTrace = db.one<{ stage: string; status: string }>(
      "SELECT stage, status FROM action_traces WHERE trace_id = ? AND stage = 'retry' AND status = 'blocked' ORDER BY id DESC LIMIT 1",
      `approval:${id1}`,
    );
    assert.deepEqual({ ...blockedTrace }, { stage: "retry", status: "blocked" });

    // delivery=expired -> 410
    db.run("UPDATE outbox SET status = 'expired' WHERE id = ?", obBefore.id);
    const rObExpired = await api.dispatch(req("POST", `/api/v1/approvals/${id1}/retry`, {}), CLIENT);
    assert.equal(rObExpired.status, 410);
    assert.equal(Conflict.parse(rObExpired.body).approval?.delivery?.status, "expired");

    // Now drain to sent and verify sent -> 409
    db.run("UPDATE outbox SET status = 'failed' WHERE id = ?", obBefore.id);
    shouldFail = false;
    const rOk2 = await api.dispatch(req("POST", `/api/v1/approvals/${id1}/retry`, {}), CLIENT);
    assert.equal(rOk2.status, 200);
    await outbox.drain();
    const rSent = await api.dispatch(req("POST", `/api/v1/approvals/${id1}/retry`, {}), CLIENT);
    assert.equal(rSent.status, 409);
    assert.equal(Conflict.parse(rSent.body).approval?.delivery?.status, "sent");

    // 2. approved + unrouted -> register channel -> retry 200 -> drain to sent
    unregisterChannel("feishu");
    const idUnrouted = submitApproval(db, SEND_SPEC({ title: "未连接渠道测试" }));
    decide(db, idUnrouted, { decision: "approve", by: { kind: "device", device_id: PHONE } });
    await outbox.drain();
    assert.equal(db.one<{ status: string }>("SELECT status FROM outbox WHERE approval_id = ?", idUnrouted)?.status, "unrouted");
    const feishu2 = fakeChannel("feishu", () => ({ ok: true, msg_id: "om_sent_unrouted" }));
    registerChannel(feishu2);
    const rUnrouted = await api.dispatch(req("POST", `/api/v1/approvals/${idUnrouted}/retry`, {}), CLIENT);
    assert.equal(rUnrouted.status, 200);
    await outbox.drain();
    assert.equal(db.one<{ status: string }>("SELECT status FROM outbox WHERE approval_id = ?", idUnrouted)?.status, "sent");
    assert.equal(feishu2.sent.length, 1);

    // 3. pending / rejected / expired / superseded / invalidated approvals
    const idPending = submitApproval(db, SEND_SPEC({ title: "待批" }));
    assert.equal((await api.dispatch(req("POST", `/api/v1/approvals/${idPending}/retry`, {}), CLIENT)).status, 409);

    const idRejected = submitApproval(db, SEND_SPEC({ title: "已拒" }));
    decide(db, idRejected, { decision: "reject", by: { kind: "device", device_id: PHONE } });
    assert.equal((await api.dispatch(req("POST", `/api/v1/approvals/${idRejected}/retry`, {}), CLIENT)).status, 409);

    for (const goneStatus of ["expired", "superseded", "invalidated"] as const) {
      const idGone = submitApproval(db, SEND_SPEC({ title: `gone-${goneStatus}` }));
      db.run("UPDATE approvals SET status = ? WHERE id = ?", goneStatus, idGone);
      const rGone = await api.dispatch(req("POST", `/api/v1/approvals/${idGone}/retry`, {}), CLIENT);
      assert.equal(rGone.status, 410, `expected 410 for approval.status=${goneStatus}`);
    }

    // 4. non-send kinds (plan / glance) -> 400
    const idPlan = submitApproval(db, { kind: "plan", title: "方案卡", draft: "执行计划" });
    assert.equal((await api.dispatch(req("POST", `/api/v1/approvals/${idPlan}/retry`, {}), CLIENT)).status, 400);
    const idGlance = submitApproval(db, { kind: "glance", title: "看一眼", options: [{ id: "ok", label: "行" }] });
    assert.equal((await api.dispatch(req("POST", `/api/v1/approvals/${idGlance}/retry`, {}), CLIENT)).status, 400);

    // 5. missing id -> 404
    assert.equal((await api.dispatch(req("POST", "/api/v1/approvals/999999/retry", {}), CLIENT)).status, 404);

    // 6. node role or unpaired client -> 403
    assert.equal((await api.dispatch(req("POST", `/api/v1/approvals/${id1}/retry`, {}), NODE)).status, 403);
    assert.equal((await api.dispatch(req("POST", `/api/v1/approvals/${id1}/retry`, {}), STRANGER)).status, 403);
  } finally {
    ctx.done();
  }
});

test("POST /api/v1/approvals/:id/retry: client_ops idempotency prevents double send & extends expired send_by for Feishu approvedAsSent", async () => {
  const sentCalls: { args: string[]; stdin?: string }[] = [];
  const fakeLark: Lark = async (args, stdin) => {
    if (args[0] === "auth") return "{}";   // the user-identity probe, not a send
    sentCalls.push({ args, stdin });
    return JSON.stringify({ data: { message_id: "om_user_sent_01" } });
  };
  const ch = fakeChannel("feishu", (row) => {
    if (row.kind === "card") return { ok: true, msg_id: "om_card_02" };
    return { ok: true, msg_id: "om_sent_02" };
  });
  const ctx = await setup("retry-idem-window", ch);
  try {
    const { db, api, outbox } = ctx;

    // Part A: client_ops idempotency across replay even after drain completes
    const idA = submitApproval(db, SEND_SPEC({ title: "幂等重放测试" }));
    decide(db, idA, { decision: "approve", by: { kind: "device", device_id: PHONE } });
    db.run("UPDATE outbox SET status = 'failed', error = 'temp err' WHERE approval_id = ?", idA);
    const sameOp = opId();
    const first = await api.dispatch(req("POST", `/api/v1/approvals/${idA}/retry`, {}, sameOp), CLIENT);
    assert.equal(first.status, 200);
    await outbox.drain();
    const sentCountAfterFirst = ch.sent.filter((r) => r.approval_id === idA).length;
    assert.equal(sentCountAfterFirst, 1);

    // Replay with the exact same client_op_id after it already became sent -> replays stored 200 without re-sending
    const replay = await api.dispatch(req("POST", `/api/v1/approvals/${idA}/retry`, {}, sameOp), CLIENT);
    assert.equal(replay.status, 200);
    await outbox.drain();
    assert.equal(ch.sent.filter((r) => r.approval_id === idA).length, 1);

    // Part B: send_by / expires_at renewal passes real FeishuChannel.approvedAsSent
    unregisterChannel("feishu");
    const feishuReal = new FeishuChannel({ lark: fakeLark });
    registerChannel(feishuReal);

    const idB = submitApproval(db, SEND_SPEC({ title: "过期续期实发测试", draft: "确认按期交付" }));
    decide(db, idB, { decision: "approve", by: { kind: "device", device_id: PHONE } });
    // Simulate a previous failed attempt followed by 3 hours passing (past original send_by/expires_at)
    const expiredAt = Date.now() - 60_000;
    db.run("UPDATE approvals SET expires_at = ? WHERE id = ?", expiredAt, idB);
    db.run("UPDATE outbox SET status = 'failed', error = 'permission 99991672', send_by = ? WHERE approval_id = ?", expiredAt, idB);

    const rRenew = await api.dispatch(req("POST", `/api/v1/approvals/${idB}/retry`, {}), CLIENT);
    assert.equal(rRenew.status, 200);
    const renewedExp = db.one<{ expires_at: number }>("SELECT expires_at FROM approvals WHERE id = ?", idB)!.expires_at;
    assert.ok(renewedExp > Date.now() + 15 * 60_000, "retry must renew expires_at & send_by window");

    await outbox.drain();
    assert.equal(db.one<{ status: string }>("SELECT status FROM outbox WHERE approval_id = ?", idB)?.status, "sent");
    assert.equal(sentCalls.length, 1);
    const callPayload = [...sentCalls[0]!.args, sentCalls[0]!.stdin ?? ""].join(" ");
    assert.ok(callPayload.includes("确认按期交付"));
  } finally {
    ctx.done();
  }
});

test("handleApprovalDeliverySettled: safe client lane routing, unknown wording, and 4-layer anti-loop guarantee", async () => {
  let mode: "fail" | "unknown" = "fail";
  const feishu = fakeChannel("feishu", (row) => {
    if (row.kind === "card") return { ok: true, msg_id: "om_card_loop" };
    if (mode === "unknown") return { ok: false, error: "socket closed mid-response", unknown: true };
    return { ok: false, error: "token invalid 99991663", retry: false };
  });
  const ctx = await setup("delivery-receipts", feishu);
  try {
    const { db, outbox } = ctx;
    // Configure owner DM chat so the optional Feishu DM fallback is exercised AND fails too!
    db.kvSet(OWNER_DM_KEY, "oc_fakedm_owner");

    // 1. Client thread `console:t:th_ux1` -> receipt lands directly in `console:t:th_ux1`
    db.run(
      "INSERT INTO threads(id, lane, kind, domain, title, created_at, last_item_at) VALUES ('th_ux1', 'console:t:th_ux1', 'general', 'work', '测试线程', 100, 100)",
    );
    const idClient = submitApproval(db, SEND_SPEC({
      title: "客户端发起的外发",
      draft: "客户端确认文本",
      origin_lane: "console:t:th_ux1",
    }));
    decide(db, idClient, { decision: "approve", by: { kind: "device", device_id: PHONE } });
    await outbox.drain();
    // Drain multiple extra rounds: the Feishu DM fallback receipt itself fails with `token invalid`!
    await outbox.drain();
    await outbox.drain();

    const itemsInThread = db.all<{ name: string; status: string; body_json: string }>(
      "SELECT name, status, body_json FROM run_items WHERE lane = 'console:t:th_ux1' AND kind = 'notice'",
    );
    assert.equal(itemsInThread.length, 1, "must write exactly 1 local notice without looping");
    assert.equal(itemsInThread[0]!.name, "approval_delivery_failed");
    assert.equal(itemsInThread[0]!.status, "error");
    const body1 = JSON.parse(itemsInThread[0]!.body_json) as { text: string; approved_text: string; delivery_status: string };
    assert.equal(body1.approved_text, "客户端确认文本");
    assert.equal(body1.delivery_status, "failed");
    assert.match(body1.text, /登录凭证已失效或未授权/);
    assert.match(body1.text, /客户端确认文本/);
    assert.equal(body1.text.includes("\u4e3b\u4eba"), false);

    // Outbox convergence check: original approval send + 1 delivery-notice DM (never a second notice)
    const noticeRows = db.all<{ idem_key: string; approval_id: number | null; status: string; target_json: string }>(
      "SELECT idem_key, approval_id, status, target_json FROM outbox WHERE idem_key LIKE 'delivery-notice:%'",
    );
    assert.equal(noticeRows.length, 1);
    assert.equal(noticeRows[0]!.approval_id, null);
    assert.equal(noticeRows[0]!.status, "failed");
    assert.equal(JSON.parse(noticeRows[0]!.target_json).chat, "oc_fakedm_owner");

    // 2. External group / triage origin -> NEVER writes to external group lane, falls back to `console:main`
    mode = "unknown";
    const idExt = submitApproval(db, SEND_SPEC({
      title: "外部群回复",
      draft: "已收到需求，明天给出排期。",
      origin_lane: "feishu:group:oc_fakechat01",
    }));
    decide(db, idExt, { decision: "approve", by: { kind: "device", device_id: PHONE } });
    await outbox.drain();

    const extItems = db.all("SELECT * FROM run_items WHERE lane = 'feishu:group:oc_fakechat01'");
    assert.equal(extItems.length, 0, "must never write delivery receipt into an external group lane");
    const mainItems = db.all<{ body_json: string }>(
      "SELECT body_json FROM run_items WHERE lane = 'console:main' AND name = 'approval_delivery_failed'",
    );
    assert.equal(mainItems.length, 1);
    const unknownBody = JSON.parse(mainItems[0]!.body_json) as { text: string; delivery_status: string };
    assert.equal(unknownBody.delivery_status, "unknown");
    assert.match(unknownBody.text, /可能已经发出/);
    assert.match(unknownBody.text, /不会自动重发/);
    assert.match(unknownBody.text, /先到原渠道确认/);
    assert.match(unknownBody.text, /已收到需求，明天给出排期。/);

    // Verify humanizeDeliveryError covers all key categories
    assert.match(humanizeDeliveryError("feishu", "unrouted"), /未启用或未连接「飞书」通道插件/);
    assert.match(humanizeDeliveryError("feishu", "failed", "spawn lark-cli ENOENT"), /lark-cli/);
    assert.match(humanizeDeliveryError("feishu", "failed", "feishu bot identity is not configured"), /FEISHU_APP_ID/);
    assert.match(humanizeDeliveryError("feishu", "failed", "no chat for target"), /找不到目标会话 ID/);
  } finally {
    ctx.done();
  }
});

test("bootstrap retains undelivered approved sends and settleFromApprovals waits until outbox is sent", async () => {
  let deliverOk = false;
  const feishu = fakeChannel("feishu", (row) => {
    if (row.kind === "card") return { ok: true, msg_id: "om_card_boot" };
    return deliverOk ? { ok: true, msg_id: "om_sent_boot" } : { ok: false, error: "permission 99991672", retry: false };
  });
  const ctx = await setup("bootstrap-settle", feishu);
  try {
    const { db, api, outbox } = ctx;

    // Create an open triage event linked to a trigger message
    const evId = Number(db.run(
      "INSERT INTO events(ts, source, ref, place, place_id, actor, kind, level, summary, state, created_at) VALUES (2000, 'feishu', 'om_boot_01', '虚构项目群', 'oc_fakechat01', '张三', 'ask', 'reply', '问进度', 'open', 2000)",
    ).lastInsertRowid);
    db.run(
      "INSERT INTO messages(id, surface, chat_id, sender_kind, ts, text, event_id) VALUES ('om_boot_01', 'feishu:group', 'oc_fakechat01', 'other', 2000, '进展如何？', ?)",
      evId,
    );

    const apId = submitApproval(db, SEND_SPEC({
      title: "回复进度",
      draft: "本周五前完成联调。",
      trigger: { chat: "oc_fakechat01", msg_id: "om_boot_01", ts: 2000 },
    }));
    decide(db, apId, { decision: "approve", by: { kind: "device", device_id: PHONE } });

    // While queued: in bootstrap().approvals AND event stays open
    assert.ok(api.bootstrap().approvals.some((a) => a.id === String(apId) && a.delivery?.status === "queued"));
    assert.equal(settleFromApprovals(), 0);
    assert.equal(db.one<{ state: string }>("SELECT state FROM events WHERE id = ?", evId)?.state, "open");

    // Drain to failed: still in bootstrap().approvals AND event STILL stays open
    await outbox.drain();
    assert.ok(api.bootstrap().approvals.some((a) => a.id === String(apId) && a.delivery?.status === "failed"));
    assert.equal(settleFromApprovals(), 0);
    assert.equal(db.one<{ state: string }>("SELECT state FROM events WHERE id = ?", evId)?.state, "open");

    // Retry and drain to sent: leaves bootstrap().approvals AND settleFromApprovals closes event to done
    deliverOk = true;
    const r = await api.dispatch(req("POST", `/api/v1/approvals/${apId}/retry`, {}), CLIENT);
    assert.equal(r.status, 200);
    await outbox.drain();
    assert.equal(api.bootstrap().approvals.some((a) => a.id === String(apId)), false);
    assert.equal(settleFromApprovals(), 1);
    assert.equal(db.one<{ state: string }>("SELECT state FROM events WHERE id = ?", evId)?.state, "done");
  } finally {
    ctx.done();
  }
});
