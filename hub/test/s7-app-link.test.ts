// S7-M3 (§触6.3 手机通知第一步): an urgent Feishu card can carry 「在 App 里打开」 → untread://item/<entity>:<id>.
// The link carries the type and id only: no raw channel id (oc_…), no draft or question text. Off unless
// channels.yaml feishu.app_links is true. Every id and text here is made up.
import { test } from "node:test";
import assert from "node:assert/strict";
import { ambientHome } from "./helpers.ts";
import { channelHost } from "../src/channels/host.ts";
import { FeishuChannel } from "../src/channels/feishu/plugin.ts";
import type { Backend, Handler } from "../src/channels/feishu/backend.ts";
import type { OutboxRow } from "../src/channels/types.ts";
import { APP_ITEM_PREFIX, appItemLink } from "../src/channels/feishu/cards.ts";
import { cardOf, submitApproval } from "../src/approvals.ts";
import type { Db } from "../src/db/db.ts";
import { channelsConf } from "../src/config/load.ts";
import { parseConfig } from "../src/config/schemas.ts";
import { setQuiet } from "../src/log.ts";

setQuiet(true);

const OWNER = "ou_ownerfake_s7m3", GROUP = "oc_groupfake_s7m3", ADMIN = "oc_adminfake_s7m3";
const RAW_ID = /\b(?:oc|ou|om|omt|cli)_[0-9A-Za-z]{4,}/;
const DRAFT = "周四上午十点可以，到时见。";
const QUESTION = "演示仓库的测试要不要连集成测试一起跑";
const conf = (extra = "") => ({
  "people.yaml": `owner:\n  name: 测试用户\n  ids:\n    feishu: ${OWNER}\n`,
  "channels.yaml": `feishu:\n  admin_chat: ${ADMIN}\n${extra}`,
});

class FakeBackend implements Backend {
  calls: { method: string; path: string; data?: any }[] = [];
  async start(h: Handler, life: { ready(): void }) { void h; void life; }
  async api(method: string, path: string, data?: unknown) { this.calls.push({ method, path, data }); return { message_id: "om_sentfake_s7m3", items: [] }; }
  state() { return "open"; }
  async close() {}
}

async function bench(tag: string, extra: string) {
  const { db } = await ambientHome(tag, conf(extra), "FEISHU_APP_ID=cli_fakeappid_s7m3\nFEISHU_APP_SECRET=fake-app-secret-not-real-s7m3\n");
  const b = new FakeBackend();
  const p = new FeishuChannel({ backend: () => b, lark: async () => "{}", observe: false, say: () => {} });
  await p.start({ ...channelHost(db), kick: () => {} });
  return { db, b, p };
}

const row = (payload: string): OutboxRow => ({ id: 1, approval_id: null, run_id: null, lane: null, channel: "feishu", kind: "card", card_id: null,
  as_identity: "bot", target: { chat_id: ADMIN }, payload, idem_key: "sbot-ob-s7m3", send_by: null, attempts: 0 });

/** every open_url on the card (the button's behaviours) */
function openUrls(card: unknown): string[] {
  const out: string[] = [];
  const walk = (n: unknown) => {
    if (Array.isArray(n)) { for (const x of n) walk(x); return; }
    if (!n || typeof n !== "object") return;
    const o = n as Record<string, unknown>;
    if (o.type === "open_url") for (const k of ["default_url", "pc_url", "ios_url", "android_url"]) if (typeof o[k] === "string") out.push(o[k] as string);
    for (const v of Object.values(o)) walk(v);
  };
  walk(card);
  return out;
}

/** the approval card exactly as the outbox would hand it to Feishu: cardOf() → plugin send → interactive JSON */
async function sentCard(b: FakeBackend, p: FeishuChannel, payload: unknown) {
  const r = await p.send(row(JSON.stringify(payload)));
  assert.equal(r.ok, true);
  const call = b.calls.at(-1)!;
  assert.equal(call.data.msg_type, "interactive");
  return JSON.parse(call.data.content);
}

function sendApproval(db: Db) {
  return submitApproval(db, {
    kind: "send", title: "回虚构项目群", draft: DRAFT, channel: "feishu", target: { chat_id: GROUP, message_id: "om_trigfake_s7m3" },
    as_identity: "bot", origin_lane: "feishu:dm:owner", requester: "test",
    context: { chat_name: "虚构项目群", sender_name: "虚构同事", trigger_text: "周四能对一下吗？" },
    trigger: { chat: GROUP, msg_id: "om_trigfake_s7m3", ts: Date.now() },
  });
}

test("on: a pending send card and an ask card each carry one 在 App 里打开 link with only the type and id", async () => {
  const { db, b, p } = await bench("s7m3-on", "  app_links: true\n");
  const sendId = sendApproval(db);
  const askId = submitApproval(db, { kind: "ask", title: QUESTION, origin_lane: "feishu:dm:owner", requester: "node:fake" });

  for (const [id, text] of [[sendId, DRAFT], [askId, QUESTION]] as const) {
    const a = db.one("SELECT * FROM approvals WHERE id = ?", id)!;
    const card = await sentCard(b, p, cardOf(a));
    const app = openUrls(card).filter((u) => u.startsWith(APP_ITEM_PREFIX));
    assert.ok(app.length > 0, `card #${id} has the App link`);
    for (const u of app) {
      assert.equal(u, `untread://item/approval:${id}`, "type and id only");
      assert.doesNotMatch(u, RAW_ID, "no raw channel id in the link");
      assert.ok(!u.includes(text) && !u.includes(encodeURIComponent(text)), "no draft or question text in the link");
    }
    assert.match(JSON.stringify(card), /在 App 里打开/);
  }
});

test("off by default: no App link on any card, the rest of the card unchanged", async () => {
  const { db, b, p } = await bench("s7m3-off", "");
  const id = sendApproval(db);
  const card = await sentCard(b, p, cardOf(db.one("SELECT * FROM approvals WHERE id = ?", id)!));
  assert.equal(openUrls(card).filter((u) => u.startsWith("untread:")).length, 0);
  assert.doesNotMatch(JSON.stringify(card), /在 App 里打开/);
  assert.match(JSON.stringify(card), /发送/, "the decision buttons are still there");
});

test("on: a decided card has no App link (nothing waits for me any more)", async () => {
  const { db, b, p } = await bench("s7m3-decided", "  app_links: true\n");
  const id = sendApproval(db);
  // decided elsewhere (the App, the console): the card re-renders without buttons or links
  db.run("UPDATE approvals SET status = 'rejected', decided_at = ? WHERE id = ?", Date.now(), id);
  const after = db.one("SELECT * FROM approvals WHERE id = ?", id)!;
  assert.notEqual(after.status, "pending");
  const card = await sentCard(b, p, cardOf(after));
  assert.equal(openUrls(card).filter((u) => u.startsWith("untread:")).length, 0);
});

test("appItemLink: only the types the App opens, only plain ids, never a raw channel id", () => {
  assert.equal(appItemLink("approval", 12), "untread://item/approval:12");
  assert.equal(appItemLink("thread", "th_abc123"), "untread://item/thread:th_abc123");
  assert.equal(appItemLink("task", "t42"), "untread://item/task:t42");
  assert.equal(appItemLink("reading", 3), undefined, "personal entities are not linked");
  assert.equal(appItemLink("matter", 3), undefined);
  assert.equal(appItemLink("approval", 0), undefined);
  assert.equal(appItemLink("approval", 1.5), undefined);
  assert.equal(appItemLink("approval", "12 发给张三"), undefined, "no text rides along");
  assert.equal(appItemLink("approval", "12?x=1"), undefined);
  assert.equal(appItemLink("thread", "oc_groupfake_s7m3"), undefined, "a chat id is never an App id");
  assert.equal(appItemLink("thread", "ou_ownerfake_s7m3"), undefined);
  assert.equal(appItemLink("approval", undefined), undefined);
});

test("the switch: channels.yaml feishu.app_links, a boolean, off when unset", async () => {
  await ambientHome("s7m3-conf", conf(""));
  assert.equal(channelsConf().feishu.app_links, false);
  assert.equal(parseConfig("channels.yaml", { feishu: { app_links: true } }).success, true);
  assert.equal(parseConfig("channels.yaml", { feishu: { app_links: "yes" } }).success, false, "only true / false");
});
