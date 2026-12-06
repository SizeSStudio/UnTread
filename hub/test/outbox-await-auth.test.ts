// S3 外发卡可信: an approved send-as-me with no user authorisation is parked as `awaiting_auth` (not failed), the card
// says why and where to fix it, and once authorisation is back it goes out by itself exactly once with the same
// idempotency key. Nothing here loosens an approval: every row still needs its own approved card (approvedAsSent).
// Fictional ids, names and text only.
import { test } from "node:test";
import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import type { Req } from "../../protocol/frames.ts";
import { openDb, type Db } from "../src/db/db.ts";
import { setDb } from "../src/db/ambient.ts";
import { clearChannels, registerChannel } from "../src/channels/registry.ts";
import { OWNER_DM_KEY } from "../src/channels/feishu/state.ts";
import { FeishuChannel } from "../src/channels/feishu/plugin.ts";
import { userSendBlockOfError, userSendBlocker, type Lark } from "../src/channels/feishu/user.ts";
import { createApi, type Api, type DispatchCaller } from "../src/api/index.ts";
import { ensureMainThread } from "../src/api/writes.ts";
import { approvalView } from "../src/api/views.ts";
import { Outbox, awaitAuthCode } from "../src/outbox.ts";
import { decide, deliveryInfo, handleApprovalDeliverySettled, submitApproval, type ApprovalSpec } from "../src/approvals.ts";
import { w1dHome } from "./w1d-helpers.ts";

const PHONE = "e".repeat(64);
const CLIENT: DispatchCaller = { device_id: PHONE, role: "client" };

let seq = 0;
const req = (method: Req["method"], path: string, body?: unknown): Req =>
  ({ t: "req", id: ++seq, method, path, ...(body !== undefined ? { body } : {}), client_op_id: `op_${randomBytes(8).toString("hex")}` });

/** a lark-cli double: `auth status` answers per `authed`, sends are recorded and answer per `sendErr` */
function fakeLark() {
  const st = { authed: false, sendErr: undefined as string | undefined, probes: 0, sends: [] as { args: string[]; stdin?: string }[] };
  const lark: Lark = async (args, stdin) => {
    if (args[0] === "auth" && args[1] === "status") {
      st.probes++;
      return JSON.stringify({ identities: { bot: { status: "ready" }, ...(st.authed ? { user: { status: "ready" } } : {}) } });
    }
    if (args[0] === "im") {
      if (st.sendErr) throw new Error(st.sendErr);
      st.sends.push({ args, stdin });
      return JSON.stringify({ data: { message_id: `om_user_sent_${st.sends.length}` } });
    }
    return "{}";
  };
  return { lark, st };
}

interface Ctx { db: Db; api: Api; outbox: Outbox; blobs: string; done: () => void }

async function setup(tag: string, lark: Lark): Promise<Ctx> {
  clearChannels();
  const home = await w1dHome(tag);
  const db = openDb(home.db);
  setDb(db);
  ensureMainThread(db);
  db.run("INSERT INTO devices(id, role, name, public_key, created_at) VALUES (?, 'client', 'phone', ?, ?)", PHONE, Buffer.alloc(32, 5), Date.now());
  registerChannel(new FeishuChannel({ lark, observe: false, userProbeMs: 0 }));
  const outbox = new Outbox(db);
  outbox.onSettled((row, st, detail) => handleApprovalDeliverySettled(db, home.blobs, row, st, detail));
  const api = createApi({ db, blobs: home.blobs, hubSha: () => "testsha", pump: { batch: 7, beatMs: 0 } });
  return { db, api, outbox, blobs: home.blobs, done: () => { outbox.stop(); clearChannels(); setDb(undefined); db.close(); } };
}

const SPEC = (over: Partial<ApprovalSpec> = {}): ApprovalSpec => ({
  kind: "send", title: "回复 · 演示项目群", draft: "周五下午三点同步方案。", channel: "feishu", as_identity: "user", origin_lane: "triage",
  target: { channel: "feishu", chat_id: "oc_demo_chat01", message_id: "om_demo_01", in_thread: false, surface: "feishu:group" },
  context: { chat_name: "演示项目群", sender_name: "林演示", trigger_text: "方案什么时候发？" },
  ...over,
});

const approve = (db: Db, id: number) => decide(db, id, { decision: "approve", by: { kind: "device", device_id: PHONE } });
const ob = (db: Db, id: number) => db.one<{ id: number; status: string; attempts: number; error: string | null; idem_key: string; next_try: number | null }>(
  "SELECT id, status, attempts, error, idem_key, next_try FROM outbox WHERE approval_id = ?", id)!;
const changes = (db: Db, id: number) => db.one<{ n: number }>("SELECT COUNT(*) n FROM change_log WHERE entity = 'approval' AND ref = ?", String(id))!.n;

test("no user authorisation: approved send parks as awaiting_auth, says why, then goes out once when authorised", async () => {
  const { lark, st } = fakeLark();
  const ctx = await setup("await-auth-resume", lark);
  try {
    const { db, api, outbox, blobs } = ctx;
    const id = submitApproval(db, SPEC());
    assert.equal(approve(db, id).ok, true);
    await outbox.drain();

    // parked, not failed: no attempt spent, nothing sent, the approval's result says so
    let o = ob(db, id);
    assert.equal(o.status, "awaiting_auth");
    assert.equal(o.attempts, 0);
    assert.equal(awaitAuthCode(o.error), "user_auth_missing");
    assert.equal(o.idem_key, `approval:${id}`);
    assert.equal(st.sends.length, 0);
    assert.equal(db.one<{ result: string }>("SELECT result FROM approvals WHERE id = ?", id)!.result, "awaiting_auth");

    // the client sees why, where to fix it, and that retry is allowed
    const view = approvalView(db, blobs, db.one("SELECT * FROM approvals WHERE id = ?", id)!);
    assert.equal(view.delivery?.status, "awaiting_auth");
    assert.equal(view.delivery?.reason_code, "user_auth_missing");
    assert.equal(view.delivery?.action_hint, "settings:connectors");
    assert.equal(view.delivery?.retryable, true);
    assert.match(String(view.delivery?.reason), /个人身份未授权.*授权后自动发出/);
    // kept in bootstrap's "等你" list while parked
    assert.ok(api.bootstrap().approvals.some((a) => a.id === String(id) && a.delivery?.status === "awaiting_auth"));
    // one local notice, worded as waiting (not as a failure)
    const notices = db.all<{ body_json: string; status: string }>("SELECT body_json, status FROM run_items WHERE kind = 'notice' AND name = 'approval_delivery_awaiting_auth'");
    assert.equal(notices.length, 1);
    assert.match(JSON.parse(notices[0]!.body_json).text, /等授权/);
    assert.equal(db.one<{ n: number }>("SELECT COUNT(*) n FROM run_items WHERE name = 'approval_delivery_failed'")!.n, 0);

    // before its recheck time nothing is asked again
    const probes = st.probes;
    await outbox.drain();
    assert.equal(st.probes, probes);

    // rechecked while still unauthorised: stays parked, no status churn, no second notice
    const before = changes(db, id);
    db.run("UPDATE outbox SET next_try = 0 WHERE id = ?", o.id);
    await outbox.drain();
    assert.equal(st.probes, probes + 1);
    assert.equal(ob(db, id).status, "awaiting_auth");
    assert.equal(ob(db, id).attempts, 0);
    assert.equal(changes(db, id), before, "a recheck must not emit approval events");
    assert.equal(db.one<{ n: number }>("SELECT COUNT(*) n FROM run_items WHERE name = 'approval_delivery_awaiting_auth'")!.n, 1);

    // authorised: the next recheck sends it, exactly once, with the original idempotency key
    st.authed = true;
    db.run("UPDATE outbox SET next_try = 0 WHERE id = ?", o.id);
    await outbox.drain();
    o = ob(db, id);
    assert.equal(o.status, "sent");
    assert.equal(o.idem_key, `approval:${id}`);
    assert.equal(st.sends.length, 1);
    const args = st.sends[0]!.args;
    assert.equal(args[args.indexOf("--idempotency-key") + 1], `approval:${id}`);
    assert.equal(st.sends[0]!.stdin, "周五下午三点同步方案。");
    assert.equal(db.one<{ result: string }>("SELECT result FROM approvals WHERE id = ?", id)!.result, "sent");

    // nothing more goes out afterwards
    db.run("UPDATE outbox SET next_try = 0 WHERE id = ?", o.id);
    await outbox.drain();
    assert.equal(st.sends.length, 1);
    assert.equal(api.bootstrap().approvals.some((a) => a.id === String(id)), false);
  } finally {
    ctx.done();
  }
});

test("an auth error from the send itself also parks the row; retry asks again now; a refusal is still final", async () => {
  const { lark, st } = fakeLark();
  st.authed = true;
  st.sendErr = "lark-cli im +messages-send failed: {\"code\":99991677,\"msg\":\"token expired\"}";
  const ctx = await setup("await-auth-senderr", lark);
  try {
    const { db, api, outbox } = ctx;
    const id = submitApproval(db, SPEC({ title: "回复 · 演示项目群 2" }));
    approve(db, id);
    await outbox.drain();
    assert.equal(ob(db, id).status, "awaiting_auth");
    assert.equal(awaitAuthCode(ob(db, id).error), "user_auth_expired");
    assert.equal(ob(db, id).attempts, 0);

    // retry while parked: allowed, requeued right away, sent once authorisation works
    st.sendErr = undefined;
    const r = await api.dispatch(req("POST", `/api/v1/approvals/${id}/retry`, {}), CLIENT);
    assert.equal(r.status, 200);
    assert.equal(ob(db, id).status, "queued");
    await outbox.drain();
    assert.equal(ob(db, id).status, "sent");
    assert.equal(st.sends.length, 1);

    // the 底线 check still runs first: text changed after approval → refused for good, never parked
    st.authed = false;
    const id2 = submitApproval(db, SPEC({ title: "回复 · 演示项目群 3", draft: "原文" }));
    approve(db, id2);
    db.run("UPDATE outbox SET payload = '被改过的正文' WHERE approval_id = ?", id2);
    await outbox.drain();
    assert.equal(ob(db, id2).status, "failed");
    assert.match(String(ob(db, id2).error), /refusing to send as the user/);
    assert.equal(st.sends.length, 1);
  } finally {
    ctx.done();
  }
});

test("parked past send_by: expires with a receipt; a batch of parked cards nudges the owner DM once", async () => {
  const { lark } = fakeLark();
  const ctx = await setup("await-auth-expire", lark);
  try {
    const { db, outbox } = ctx;
    db.kvSet(OWNER_DM_KEY, "oc_demo_owner_dm");
    const ids = Array.from({ length: 3 }, (_, i) => submitApproval(db, SPEC({ title: `回复 · 演示 ${i}`, draft: `演示正文 ${i}` })));
    for (const id of ids) approve(db, id);
    await outbox.drain();
    for (const id of ids) assert.equal(ob(db, id).status, "awaiting_auth");
    assert.equal(db.one<{ n: number }>("SELECT COUNT(*) n FROM outbox WHERE idem_key LIKE 'delivery-notice:await-auth:%'")!.n, 1);
    assert.equal(db.one<{ n: number }>("SELECT COUNT(*) n FROM run_items WHERE name = 'approval_delivery_awaiting_auth'")!.n, 3);

    // the first one runs out of time while waiting
    db.run("UPDATE outbox SET send_by = ?, next_try = 0 WHERE approval_id = ?", Date.now() - 1, ids[0]!);
    await outbox.drain();
    assert.equal(ob(db, ids[0]!).status, "expired");
    const info = deliveryInfo("feishu", "expired", ob(db, ids[0]!).error);
    assert.equal(info.retryable, false);
    assert.match(String(info.reason), /已作废/);
    const failed = db.all<{ body_json: string }>("SELECT body_json FROM run_items WHERE name = 'approval_delivery_failed'");
    assert.equal(failed.length, 1);
    assert.match(JSON.parse(failed[0]!.body_json).text, /已作废[\s\S]*演示正文 0/);
  } finally {
    ctx.done();
  }
});

test("user identity probe blocks only on positive evidence; send errors are classified", async () => {
  const answer = (out: string | Error): Lark => async () => { if (out instanceof Error) throw out; return out; };
  assert.equal(await userSendBlocker(answer(JSON.stringify({ identities: { user: { status: "ready" } } }))), null);
  assert.equal(await userSendBlocker(answer(JSON.stringify({ identities: { user: { status: "needs_refresh" } } }))), null);
  assert.equal((await userSendBlocker(answer(JSON.stringify({ identities: { bot: { status: "ready" } } }))))?.code, "user_auth_missing");
  assert.equal((await userSendBlocker(answer(JSON.stringify({ identities: { user: { status: "needs_refresh", refreshExpiresAt: "2001-01-01T00:00:00Z" } } }))))?.code, "user_auth_expired");
  assert.equal((await userSendBlocker(answer(new Error("主节点未安装 lark-cli（找不到 lark-cli）"))))?.code, "lark_cli_missing");
  // unreadable or failing probes don't park a sendable card
  assert.equal(await userSendBlocker(answer("not json")), null);
  assert.equal(await userSendBlocker(answer(JSON.stringify({ data: {} }))), null);
  assert.equal(await userSendBlocker(answer(new Error("lark-cli auth status failed: timeout"))), null);

  assert.equal(userSendBlockOfError("lark-cli im +messages-send failed: code 99991672 lack of permission")?.code, "user_scope_missing");
  assert.equal(userSendBlockOfError("lark-cli im +messages-send failed: 99991663 invalid access token")?.code, "user_auth_missing");
  assert.equal(userSendBlockOfError("lark-cli im +messages-send failed: socket hang up"), null);
});

test("Outbox CAS: concurrent retryApproval() on awaiting_auth row is not clobbered by in-flight failure or unknown callback", async () => {
  const { retryApproval } = await import("../src/approvals.ts");
  clearChannels();
  const home = await w1dHome("await-auth-cas-race");
  const db = openDb(home.db);
  setDb(db);
  ensureMainThread(db);
  db.run("INSERT INTO devices(id, role, name, public_key, created_at) VALUES (?, 'client', 'phone', ?, ?)", PHONE, Buffer.alloc(32, 5), Date.now());

  let mode: "park" | "hold_fail" | "hold_unknown" | "ok" = "park";
  let sendEntered!: () => void;
  let sendEnteredP = new Promise<void>((r) => { sendEntered = r; });
  let releaseSend!: () => void;
  let sendWaitP = new Promise<void>((r) => { releaseSend = r; });
  let sendCalls = 0;

  registerChannel({
    id: "feishu",
    caps: { cards: true },
    async send(row) {
      sendCalls += 1;
      if (mode === "park") {
        return { ok: false, error: "awaiting_auth:user_auth_missing: not authed", await_auth: true };
      }
      if (mode === "hold_fail" || mode === "hold_unknown") {
        const currentMode = mode;
        sendEntered();
        await sendWaitP;
        if (currentMode === "hold_unknown") {
          return { ok: false, error: "ambiguous stale timeout", unknown: true };
        }
        return { ok: false, error: "stale hard failure", retry: false };
      }
      return { ok: true, msg_id: `om_cas_ok_${row.id}` };
    },
  });

  const outbox = new Outbox(db);
  const settledEvents: Array<{ id: number; status: string }> = [];
  outbox.onSettled((r, s) => settledEvents.push({ id: r.id, status: s }));

  try {
    // Case 1: in-flight parked recheck resolves as hard failure AFTER concurrent retryApproval()
    const id1 = submitApproval(db, SPEC({ title: "CAS 并发重试测试 1" }));
    assert.equal(approve(db, id1).ok, true);
    await outbox.drain();
    assert.equal(ob(db, id1).status, "awaiting_auth");

    mode = "hold_fail";
    db.run("UPDATE outbox SET next_try = 0 WHERE approval_id = ?", id1);
    const drainInFlight1 = outbox.drain();
    await sendEnteredP;

    // Concurrent retryApproval() while parked recheck is still awaiting ch.send()
    const retried1 = retryApproval(db, id1, { by: { kind: "device", device_id: PHONE } });
    assert.equal(retried1.ok, true);
    assert.equal(ob(db, id1).status, "queued");
    assert.equal(db.one<{ result: string | null }>("SELECT result FROM approvals WHERE id = ?", id1)!.result, null);

    // Now the stale in-flight recheck resolves with retry: false -> CAS MUST ignore it!
    const settledBefore1 = settledEvents.length;
    releaseSend();
    await drainInFlight1;

    assert.equal(ob(db, id1).status, "queued", "stale failure callback must not clobber retried queued row");
    assert.equal(ob(db, id1).error, null);
    assert.equal(db.one<{ result: string | null }>("SELECT result FROM approvals WHERE id = ?", id1)!.result, null);
    assert.equal(settledEvents.length, settledBefore1, "stale failure must not emit settled event");

    // Next drain delivers the retried row cleanly!
    mode = "ok";
    await outbox.drain();
    assert.equal(ob(db, id1).status, "sent");
    assert.equal(db.one<{ result: string | null }>("SELECT result FROM approvals WHERE id = ?", id1)!.result, "sent");

    // Case 2: in-flight parked recheck resolves as `unknown` AFTER concurrent retryApproval()
    mode = "park";
    const id2 = submitApproval(db, SPEC({ title: "CAS 并发重试测试 2" }));
    assert.equal(approve(db, id2).ok, true);
    await outbox.drain();
    assert.equal(ob(db, id2).status, "awaiting_auth");

    sendEnteredP = new Promise<void>((r) => { sendEntered = r; });
    sendWaitP = new Promise<void>((r) => { releaseSend = r; });
    mode = "hold_unknown";
    db.run("UPDATE outbox SET next_try = 0 WHERE approval_id = ?", id2);
    const drainInFlight2 = outbox.drain();
    await sendEnteredP;

    const retried2 = retryApproval(db, id2, { by: { kind: "device", device_id: PHONE } });
    assert.equal(retried2.ok, true);
    releaseSend();
    await drainInFlight2;

    assert.equal(ob(db, id2).status, "queued", "stale unknown callback must not clobber retried queued row");
    mode = "ok";
    await outbox.drain();
    assert.equal(ob(db, id2).status, "sent");
    assert.ok(sendCalls >= 6);
  } finally {
    outbox.stop();
    clearChannels();
    setDb(undefined);
    db.close();
  }
});

