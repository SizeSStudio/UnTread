// S4 regression: a reminder must say who, in which chat, what to answer and what happens after — and never show a raw
// channel id (oc_…). Fictional rewrite of the complaint: messages from a group the bot sits in come in through the
// event path with no chat or sender name, the model echoed the id it was shown, and the card said 「群 · ?」.
import { test } from "node:test";
import assert from "node:assert/strict";
import { ambientHome } from "./helpers.ts";
import { all, one, run } from "../src/db/ambient.ts";
import { Triage } from "../src/triage/triage.ts";
import type { NoticeBatch } from "../src/triage/prompts.ts";
import { triageNoticeCard } from "../src/channels/feishu/cards.ts";
import { eventsMorningText, recordEvent } from "../src/ledgers/events.ts";
import { setQuiet } from "../src/log.ts";

setQuiet(true);

const OWNER = "ou_ownerfake_s4b";
const PEER = "ou_peerfake_s4b";
const GROUP = "oc_groupfake_s4b";
const NAMED = "oc_namedfake_s4b";
const RAW_ID = /\b(?:oc|ou|om|omt|cli)_[0-9A-Za-z]{4,}/;
const CONF = {
  "people.yaml": `owner:\n  name: 测试用户\n  ids:\n    feishu: ${OWNER}\n`,
  "channels.yaml": "feishu:\n  mode: shadow\n",
  "groups.yaml": "reviewed: true\ndefault: always\n",
  "gate.yaml": "attention:\n  wait_minutes: 0\n  escalate_wait_minutes: 0\n",
  "sources.yaml": "feishu:\n  draft:\n    group: false\n    dm: false\n",
};

/** a group message as the bot's event path records it: no chat_name, no sender_name, no link */
function eventPathMsg(id: string, chat: string, text: string, ts: number, sender = PEER) {
  run(`INSERT INTO messages(id, surface, chat_id, sender_id, sender_kind, ts, text, raw_json, domain, triage_status)
       VALUES(?,?,?,?,?,?,?,?,?,?)`, id, "feishu:group", chat, sender, "other", ts, text,
  JSON.stringify({ message_type: "text", via: "event", mentions: [OWNER] }), "work", "pending");
}

async function runTriage(sum: string) {
  const prompts: string[] = [];
  let notice: { text: string; batch?: NoticeBatch } | undefined;
  const triage = new Triage({
    complete: async (o) => {
      prompts.push(String(o.user));
      return { items: [{ i: 0, action: "notify", why: sum }], events: [{ from: [0], kind: "ask", level: "reply", sum }] };
    },
    notice: (text, batch) => { notice = { text, batch }; },
  });
  await triage.tick();
  return { prompts, notice };
}

test("no oc_ id reaches the model, the event, the notice text or the card; an unknown group reads 「未命名群聊」 with the line", async () => {
  const { db } = await ambientHome("s4-names-unnamed", CONF);
  try {
    eventPathMsg("om_s4b_ask1", GROUP, "@测试用户 虚构排期表周三前能定吗", Date.now() - 60_000);
    // the model echoes the id it was shown in the header
    const { prompts, notice } = await runTriage(`${GROUP} 里有人问排期表周三前能否定稿`);
    assert.ok(prompts.length, "the model was called");
    assert.doesNotMatch(prompts[0]!, new RegExp(GROUP), "the classify prompt names the place without its id");
    const ev = one("SELECT place, summary FROM events WHERE ref='om_s4b_ask1'")!;
    assert.equal(ev.place, "未命名群聊");
    assert.doesNotMatch(String(ev.summary), RAW_ID);
    assert.ok(notice, "a notice went out");
    assert.doesNotMatch(notice!.text, RAW_ID);
    const card = JSON.stringify(triageNoticeCard({ ...notice!.batch!, batchId: "b_s4b" }));
    assert.doesNotMatch(card, RAW_ID);
    assert.match(card, /未命名群聊/);
    assert.match(card, /虚构排期表周三前能定吗/, "the latest line itself is quoted");
  } finally { db.close(); }
});

test("names come from the chat list and from the sender's other messages", async () => {
  const { db } = await ambientHome("s4-names-known", CONF);
  try {
    run("INSERT INTO chats(chat_id, name, external, muted, chat_mode, seen_at) VALUES(?,?,0,0,'group',?)", NAMED, "虚构产品群", Date.now());
    // an older message (search path) carries the peer's name
    run(`INSERT INTO messages(id, surface, chat_id, sender_id, sender_kind, ts, text, raw_json, domain, triage_status)
         VALUES(?,?,?,?,?,?,?,?,?,?)`, "om_s4b_old", "feishu:group", NAMED, PEER, "other", Date.now() - 86400_000, "早",
    JSON.stringify({ chat_name: "虚构产品群", sender_name: "虚构同事丙" }), "work", "done");
    eventPathMsg("om_s4b_ask2", NAMED, "@测试用户 虚构需求文档评审你来吗", Date.now() - 60_000);
    const { notice } = await runTriage("同事问需求评审是否参加");
    const ev = one("SELECT place, actor FROM events WHERE ref='om_s4b_ask2'")!;
    assert.equal(ev.place, "虚构产品群");
    assert.equal(ev.actor, "虚构同事丙");
    const card = JSON.stringify(triageNoticeCard({ ...notice!.batch!, batchId: "b_s4b2" }));
    assert.match(card, /群「虚构产品群」/);
    assert.match(card, /虚构同事丙/);
  } finally { db.close(); }
});

test("the card says what to answer and what happens after he answers", async () => {
  const { db } = await ambientHome("s4-names-ask", CONF);
  try {
    eventPathMsg("om_s4b_ask3", GROUP, "@测试用户 虚构报价单今天能给吗", Date.now() - 60_000);
    const { notice } = await runTriage("同事要今天给报价单");
    const card = JSON.stringify(triageNoticeCard({ ...notice!.batch!, batchId: "b_s4b3" }));
    assert.match(card, /要你回：同事要今天给报价单/);
    assert.match(card, /回完/);
    assert.match(card, /自动/);
    assert.match(notice!.text, /回完/);
  } finally { db.close(); }
});

test("an escalation to the main agent and the morning report never carry the raw chat id", async () => {
  const { db } = await ambientHome("s4-names-escalate", CONF);
  try {
    db.kvSet("feishu.owner_dm", "oc_ownerdmfake_s4b");
    eventPathMsg("om_s4b_urgent", GROUP, "@测试用户 线上虚构服务挂了", Date.now() - 60_000);
    const triage = new Triage({
      complete: async () => ({ items: [{ i: 0, action: "escalate", why: "线上故障" }], events: [{ from: [0], kind: "risk", level: "decide", sum: "线上虚构服务故障" }] }),
      notice: () => {},
    });
    await triage.tick();
    const rows = all("SELECT payload_json FROM inbox WHERE source='triage'");
    assert.ok(rows.length, "escalated");
    assert.doesNotMatch(String(rows[0]!.payload_json), new RegExp(GROUP));
    assert.match(String(rows[0]!.payload_json), /未命名群聊/);
    // an older event stored with no place
    recordEvent({ source: "feishu", ref: "om_s4b_legacy", ts: Date.now() - 3600_000, kind: "ask", level: "reply", summary: "虚构合同待回", place: null, place_id: GROUP });
    const text = eventsMorningText(Date.now() - 86400_000);
    assert.doesNotMatch(text, RAW_ID);
    assert.match(text, /「未命名群聊」/);
  } finally { db.close(); }
});
