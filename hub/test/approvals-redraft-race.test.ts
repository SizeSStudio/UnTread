// Regression tests for BUG-10 (Issue #179):
// - Concurrent redraft vs approve/reject/expire/invalidate must never create a duplicate pending send approval.
// - Triage.redraft(id) propagates redraft_of -> sendApproval -> submitApproval.
// - Leaving pending (decide, invalidateForOwnerMessage, expire, voidCard) drops queued lane redraft inbox rows.
// Fictional data only.
import { test } from "node:test";
import assert from "node:assert/strict";
import { ambientHome } from "./helpers.ts";
import { fakeChannel } from "./w1d-helpers.ts";
import type { Db } from "../src/db/db.ts";
import { registerChannel, unregisterChannel } from "../src/channels/registry.ts";
import { setAdminSink } from "../src/notify.ts";
import {
  decide,
  invalidateForOwnerMessage,
  requestRedraft,
  submitApproval,
  sweepApprovals,
  voidCard,
} from "../src/approvals.ts";
import { Triage } from "../src/triage/triage.ts";
import { sendApproval } from "../src/main.ts";

const OWNER_DEVICE = { kind: "device" as const, device_id: "dev_fake_client" };

async function setup(tag = "approvals-redraft-race") {
  const { db } = await ambientHome(tag, {
    "people.yaml": "owner:\n  name: 测试者\n  ids:\n    feishu: ou_ownerfake0001\n",
  });
  setAdminSink(() => {});
  registerChannel(fakeChannel("feishu"));
  db.run(
    "INSERT INTO devices(id, role, name, public_key, created_at) VALUES ('dev_fake_client', 'client', 'laptop', ?, ?)",
    Buffer.alloc(32, 3),
    Date.now(),
  );
  return {
    db,
    done() {
      unregisterChannel("feishu");
      db.close();
    },
  };
}

function seedGroupMessage(db: Db, msgId: string, chatId = "oc_fake_grp_1") {
  db.run(
    `INSERT INTO messages(id, surface, chat_id, sender_id, sender_kind, ts, text, raw_json, domain, triage_status)
     VALUES (?, 'feishu:group', ?, 'ou_other_1', 'other', ?, '请确认一下下周安排', ?, 'work', 'done')`,
    msgId,
    chatId,
    Date.now() - 5000,
    JSON.stringify({ chat_name: "虚构项目群", sender_name: "林同学", link: `https://example.invalid/${msgId}` }),
  );
}

test("BUG-10: RequestRedraft -> StartRedraft -> ApproveCard1 -> RedraftSubmit never inserts a second send card", async () => {
  const { db, done } = await setup();
  try {
    const msgId = "om_race_approve_1";
    seedGroupMessage(db, msgId);

    // 1) Initial pending send card from triage
    const id1 = submitApproval(db, {
      kind: "send",
      title: "回复 · 虚构项目群",
      draft: "初稿：下周三碰一下",
      requester: "分拣起草",
      run_id: "d_init_1",
      channel: "feishu",
      as_identity: "user",
      origin_lane: "triage",
      target: { channel: "feishu", chat_id: "oc_fake_grp_1", message_id: msgId, surface: "feishu:group" },
      context: { chat_name: "虚构项目群", sender_name: "林同学", trigger_text: "请确认一下下周安排" },
      checks: { hits: [] },
      trigger: { chat: "oc_fake_grp_1", msg_id: msgId, ts: 1000 },
    });

    // 2) User asks for a redraft on triage card #1
    const rr = requestRedraft(db, id1, { note: "改成下周四下午", by: OWNER_DEVICE, triage: true });
    assert.deepEqual(rr, { ok: true, via: "triage" });

    // 3) Start triage.redraft(id1), pause inside runDraft so approval can race ahead
    let draftStarted!: () => void;
    const startedP = new Promise<void>((resolve) => { draftStarted = resolve; });
    let releaseDraft!: (text: string) => void;
    const draftResultP = new Promise<string>((resolve) => { releaseDraft = resolve; });

    const seenRedraftOf: Array<number | undefined> = [];
    const submitThroughMain = sendApproval(db);
    const triage = new Triage({
      runDraft: async () => {
        draftStarted();
        return draftResultP;
      },
      commitCheck: async () => ({ hits: [] }),
      submitSend: (a) => {
        seenRedraftOf.push(a.redraft_of);
        return submitThroughMain(a);
      },
    });

    const redraftPromise = triage.redraft(id1);
    await startedP;

    // 4) While redraft is in flight, user approves card #1
    const dec = decide(db, id1, { decision: "approve", by: OWNER_DEVICE });
    assert.equal(dec.ok, true);

    // 5) Redraft finishes and tries to submit a replacement card
    releaseDraft("改稿：下周四下午三点碰一下");
    await redraftPromise;

    assert.deepEqual(seenRedraftOf, [id1], "Triage.redraft must pass redraft_of to submitSend");

    // Invariant: only 1 approval row exists, status stays approved, only 1 text outbox row exists
    const allApprovals = db.all<{ id: number; status: string }>("SELECT id, status FROM approvals ORDER BY id");
    assert.equal(allApprovals.length, 1, "must not insert a duplicate approval after original left pending");
    assert.equal(allApprovals[0]!.id, id1);
    assert.equal(allApprovals[0]!.status, "approved");

    const textOutbox = db.all("SELECT * FROM outbox WHERE kind = 'text'");
    assert.equal(textOutbox.length, 1, "only the approved send may be queued");

    const blockTrace = db.one<{ stage: string; status: string; summary: string }>(
      "SELECT stage, status, summary FROM action_traces WHERE trace_id = ? AND stage = 'redraft' ORDER BY id DESC LIMIT 1",
      `approval:${id1}`,
    );
    assert.ok(blockTrace, "must record an audit trace when dropping a stale redraft");
    assert.equal(blockTrace.status, "blocked");
  } finally {
    done();
  }
});

test("BUG-10: redraft_of is rejected when original card is rejected, expired, or invalidated; succeeds while pending", async () => {
  const { db, done } = await setup();
  try {
    const baseSpec = (msgId: string) => ({
      kind: "send" as const,
      title: `回复 · ${msgId}`,
      draft: "原始草稿",
      channel: "feishu",
      as_identity: "user" as const,
      origin_lane: "triage",
      target: { chat_id: "oc_fake_grp_1", message_id: msgId },
      trigger: { chat: "oc_fake_grp_1", msg_id: msgId, ts: 2000 },
    });

    // Case A: rejected original -> stale redraft dropped
    const idRej = submitApproval(db, baseSpec("om_rej"));
    assert.equal(decide(db, idRej, { decision: "reject", by: OWNER_DEVICE }).ok, true);
    const retRej = submitApproval(db, { ...baseSpec("om_rej"), draft: "改稿A", redraft_of: idRej });
    assert.equal(retRej, idRej);
    assert.equal(db.one<{ n: number }>("SELECT COUNT(*) AS n FROM approvals WHERE trigger_msg_id = 'om_rej'")!.n, 1);

    // Case B: expired original -> stale redraft dropped
    const idExp = submitApproval(db, baseSpec("om_exp"));
    db.run("UPDATE approvals SET expires_at = ? WHERE id = ?", Date.now() - 1000, idExp);
    assert.equal(sweepApprovals(db), 1);
    const retExp = submitApproval(db, { ...baseSpec("om_exp"), draft: "改稿B", redraft_of: idExp });
    assert.equal(retExp, idExp);
    assert.equal(db.one<{ n: number }>("SELECT COUNT(*) AS n FROM approvals WHERE trigger_msg_id = 'om_exp'")!.n, 1);

    // Case C: invalidated original -> stale redraft dropped
    const idInv = submitApproval(db, baseSpec("om_inv"));
    assert.equal(invalidateForOwnerMessage(db, { trigger_msg_id: "om_inv" }), 1);
    const retInv = submitApproval(db, { ...baseSpec("om_inv"), draft: "改稿C", redraft_of: idInv });
    assert.equal(retInv, idInv);
    assert.equal(db.one<{ n: number }>("SELECT COUNT(*) AS n FROM approvals WHERE trigger_msg_id = 'om_inv'")!.n, 1);

    // Case D: still pending original -> creates new card and supersedes original atomically
    const idPending = submitApproval(db, baseSpec("om_ok"));
    const idNew = submitApproval(db, { ...baseSpec("om_ok"), draft: "改稿D", redraft_of: idPending });
    assert.notEqual(idNew, idPending);
    const oldRow = db.one<{ status: string; superseded_by: number | null }>("SELECT status, superseded_by FROM approvals WHERE id = ?", idPending)!;
    const newRow = db.one<{ status: string }>("SELECT status FROM approvals WHERE id = ?", idNew)!;
    assert.equal(oldRow.status, "superseded");
    assert.equal(oldRow.superseded_by, idNew);
    assert.equal(newRow.status, "pending");
  } finally {
    done();
  }
});

test("BUG-10: leaving pending drops queued lane redraft inbox rows across decide, invalidate, expire, and voidCard", async () => {
  const { db, done } = await setup();
  try {
    const makeLaneCard = (msgId: string) => {
      const id = submitApproval(db, {
        kind: "send",
        title: `发送 · ${msgId}`,
        draft: "待改草稿",
        channel: "feishu",
        origin_lane: "client:main",
        target: { chat_id: "oc_fake_grp_1" },
        trigger: { chat: "oc_fake_grp_1", msg_id: msgId, ts: 3000 },
      });
      const r = requestRedraft(db, id, { note: "改短一点", by: OWNER_DEVICE });
      assert.deepEqual(r, { ok: true, via: "lane" });
      return id;
    };

    const redraftRowStatus = (id: number) =>
      db.one<{ status: string }>(
        "SELECT status FROM inbox WHERE source = 'approval' AND source_msg_id LIKE ?",
        `${id}:redraft:%`,
      )!.status;

    const idDecide = makeLaneCard("om_lane_1");
    const idInvalidate = makeLaneCard("om_lane_2");
    const idExpire = makeLaneCard("om_lane_3");
    const idVoid = makeLaneCard("om_lane_4");
    const idUnrelated = makeLaneCard("om_lane_keep");

    assert.equal(redraftRowStatus(idDecide), "received");
    assert.equal(redraftRowStatus(idUnrelated), "received");

    // 1) decide()
    assert.equal(decide(db, idDecide, { decision: "approve", by: OWNER_DEVICE }).ok, true);
    assert.equal(redraftRowStatus(idDecide), "dropped");
    assert.equal(redraftRowStatus(idUnrelated), "received", "unrelated card's redraft must stay received");

    // 2) invalidateForOwnerMessage()
    assert.equal(invalidateForOwnerMessage(db, { trigger_msg_id: "om_lane_2" }), 1);
    assert.equal(redraftRowStatus(idInvalidate), "dropped");

    // 3) expire via sweepApprovals()
    db.run("UPDATE approvals SET expires_at = ? WHERE id = ?", Date.now() - 1000, idExpire);
    assert.equal(sweepApprovals(db), 1);
    assert.equal(redraftRowStatus(idExpire), "dropped");

    // 4) voidCard()
    assert.equal(voidCard(db, idVoid, { status: "invalidated", by: "code:test" }), true);
    assert.equal(redraftRowStatus(idVoid), "dropped");

    // Unrelated pending card still keeps its queued redraft intact
    assert.equal(redraftRowStatus(idUnrelated), "received");
  } finally {
    done();
  }
});

test("BUG-10: via === 'lane' redraft carries redraft_of and submitApproval drops stale redraft when parent left pending", async () => {
  const { db, done } = await setup("approvals-lane-redraft-race");
  try {
    // 1) Initial lane-originated send approval
    const id1 = submitApproval(db, {
      kind: "send",
      title: "发到群「虚构协作群」",
      draft: "初稿：明天上午对齐。",
      channel: "feishu",
      as_identity: "user",
      origin_lane: "client:main",
      target: { chat_id: "oc_fake_grp_lane", surface: "feishu:group" },
      trigger: { chat: "oc_fake_grp_lane", msg_id: "om_lane_race_1", ts: 4000 },
    });

    // 2) User requests redraft via lane -> inbox payload must carry redraft_of: id1
    const rr = requestRedraft(db, id1, { note: "改成下午三点", by: OWNER_DEVICE });
    assert.deepEqual(rr, { ok: true, via: "lane" });
    const inboxRow = db.one<{ id: number; payload_json: string }>(
      "SELECT id, payload_json FROM inbox WHERE source = 'approval' AND source_msg_id LIKE ?",
      `${id1}:redraft:%`,
    )!;
    const payload = JSON.parse(inboxRow.payload_json) as { approval_id?: number; redraft?: boolean; redraft_of?: number };
    assert.equal(payload.redraft, true);
    assert.equal(payload.redraft_of, id1, "via==='lane' redraft inbox payload must carry redraft_of");

    // 3) Simulate Dispatcher picking up the redraft inbox row into a running run (`status = 'processing'`)
    db.run("UPDATE inbox SET status = 'processing', run_id = 'r_lane_redraft_1' WHERE id = ?", inboxRow.id);

    // 4) While the lane redraft run is in flight, owner approves card #1 (processing inbox row cannot be dropped)
    assert.equal(decide(db, id1, { decision: "approve", by: OWNER_DEVICE }).ok, true);

    // 5) In-flight lane redraft finishes and calls submitApproval via L2 tool (carries run_id & origin_lane, NO explicit redraft_of)
    const ret = submitApproval(db, {
      kind: "send",
      title: "发到群「虚构协作群」",
      draft: "改稿：明天下午三点对齐。",
      channel: "feishu",
      as_identity: "user",
      origin_lane: "client:main",
      run_id: "r_lane_redraft_1",
      target: { chat_id: "oc_fake_grp_lane", surface: "feishu:group" },
    });
    assert.equal(ret, id1, "stale lane redraft must be dropped and return original id");
    const cardsAfterRace = db.all<{ id: number; status: string }>("SELECT id, status FROM approvals ORDER BY id");
    assert.equal(cardsAfterRace.length, 1, "must not insert a duplicate card after parent left pending");
    assert.equal(cardsAfterRace[0]!.status, "approved");

    const blockTrace = db.one<{ status: string }>(
      "SELECT status FROM action_traces WHERE trace_id = ? AND stage = 'redraft' ORDER BY id DESC LIMIT 1",
      `approval:${id1}`,
    );
    assert.equal(blockTrace?.status, "blocked");

    // 6) Happy path: when parent card IS still pending, lane redraft run creates new card and supersedes parent atomically
    const id2 = submitApproval(db, {
      kind: "send",
      title: "发到群「虚构协作群」",
      draft: "初稿二",
      channel: "feishu",
      as_identity: "user",
      origin_lane: "client:main",
      target: { chat_id: "oc_fake_grp_lane2", surface: "feishu:group" },
    });
    assert.deepEqual(requestRedraft(db, id2, { note: "补一句谢谢", by: OWNER_DEVICE }), { ok: true, via: "lane" });
    db.run(
      "UPDATE inbox SET status = 'processing', run_id = 'r_lane_redraft_2' WHERE source = 'approval' AND source_msg_id LIKE ?",
      `${id2}:redraft:%`,
    );
    const id3 = submitApproval(db, {
      kind: "send",
      title: "发到群「虚构协作群」",
      draft: "改稿二：谢谢！",
      channel: "feishu",
      as_identity: "user",
      origin_lane: "client:main",
      run_id: "r_lane_redraft_2",
      target: { chat_id: "oc_fake_grp_lane2", surface: "feishu:group" },
    });
    assert.notEqual(id3, id2);
    const old2 = db.one<{ status: string; superseded_by: number | null }>("SELECT status, superseded_by FROM approvals WHERE id = ?", id2)!;
    assert.equal(old2.status, "superseded");
    assert.equal(old2.superseded_by, id3);
    assert.equal(db.one<{ status: string }>("SELECT status FROM approvals WHERE id = ?", id3)!.status, "pending");
  } finally {
    done();
  }
});

