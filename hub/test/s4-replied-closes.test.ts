// S4 regression: something he already answered in Feishu must not be reminded as 「要你回」 the next day.
// Each case is a fictional rewrite of a real complaint pattern (no real chats, people or ids):
//   1. he answered while the hub was down / the Mac asleep for more than 6 h: the observer's window skipped his word;
//   2. he answered in a thread that grew on the ask after it was stored: the stored root had no thread id;
//   3. in a DM he quoted another of the peer's lines (one with no event), or spoke in a DM thread.
import { test } from "node:test";
import assert from "node:assert/strict";
import { ambientHome } from "./helpers.ts";
import { one, run } from "../src/db/ambient.ts";
import { markReplied, openAsks, recordEvent } from "../src/ledgers/events.ts";
import { Observer } from "../src/channels/feishu/observer.ts";
import type { FeishuChannel } from "../src/channels/feishu/plugin.ts";
import type { Lark } from "../src/channels/feishu/user.ts";
import { setQuiet } from "../src/log.ts";

setQuiet(true);

const OWNER = "ou_ownerfake_s4a";
const PEER = "ou_peerfake_s4a";
const GROUP = "oc_groupfake_s4a";
const DM = "oc_dmfake_s4a";

const CONF = {
  "people.yaml": `owner:\n  name: 测试用户\n  ids:\n    feishu: ${OWNER}\n`,
  "channels.yaml": "feishu:\n  mode: shadow\n",
  "groups.yaml": "reviewed: true\ndefault: always\n",
  "sources.yaml": "feishu:\n  dm: true\n  reaction_ack:\n    enabled: false\n",
};
const fakePlugin = { sendCardTo: async () => "om_fakecard_s4a" } as unknown as FeishuChannel;

/** "2026-12-03 21:05" in UTC+8, as the search API gives it (minute precision) */
const searchStamp = (ms: number) => new Date(ms + 8 * 3600_000).toISOString().slice(0, 16).replace("T", " ");

function seedAsk(o: { id: string; chat: string; surface: "feishu:group" | "feishu:p2p"; ts: number; text: string; event?: boolean }) {
  run(
    "INSERT INTO messages(id, surface, chat_id, sender_id, sender_kind, ts, text, raw_json, domain, triage_status) VALUES(?,?,?,?,?,?,?,?,?,?)",
    o.id, o.surface, o.chat, PEER, "other", o.ts, o.text,
    JSON.stringify({ chat_name: o.surface === "feishu:p2p" ? "虚构同事乙" : "虚构项目群", sender_name: "虚构同事乙" }), "work", "done",
  );
  if (o.event === false) return 0;
  const id = recordEvent({
    source: "feishu", ref: o.id, ts: o.ts, kind: "ask", level: "reply", summary: o.text,
    place: o.surface === "feishu:p2p" ? "虚构同事乙" : "虚构项目群", place_id: o.chat, actor: "虚构同事乙", domain: "work", msg_ids: [o.id],
  });
  run("UPDATE messages SET event_id=? WHERE id=?", id, o.id);
  return id;
}

/** a fake lark-cli: search honours --start / --end / --sender like the real one, mget answers from `threads` */
function fakeLark(rows: Record<string, any>[], threads: Record<string, string> = {}) {
  const calls: string[][] = [];
  const lark: Lark = async (args) => {
    calls.push(args);
    const flag = (k: string) => { const i = args.indexOf(k); return i >= 0 ? args[i + 1] : undefined; };
    if (args[1] === "+messages-search") {
      const from = Date.parse(flag("--start")!), to = Date.parse(flag("--end")!), sender = flag("--sender");
      const hit = rows.filter((r) => {
        const t = Date.parse(`${r.create_time.replace(" ", "T")}:00+08:00`);
        return t >= from && t <= to && (!sender || sender.split(",").includes(r.sender.id));
      });
      return JSON.stringify({ data: { messages: hit } });
    }
    if (args[1] === "+messages-mget") {
      const ids = String(flag("--message-ids") ?? "").split(",").filter(Boolean);
      return JSON.stringify({ data: { messages: ids.map((id) => ({ message_id: id, ...(threads[id] ? { thread_id: threads[id] } : {}) })) } });
    }
    return JSON.stringify({ data: {} });
  };
  return { lark, calls };
}

test("a reply he made while the hub was down for more than 6 hours still closes the ask", async () => {
  const { db } = await ambientHome("s4-replied-gap", CONF);
  try {
    db.kvSet("observer.chats_at", String(Date.now()));
    const now = Date.now();
    // the ask came in yesterday evening, then the hub stopped (lid closed) for 11 hours
    const ev = seedAsk({ id: "om_s4a_gap_ask", chat: DM, surface: "feishu:p2p", ts: now - 12 * 3600_000, text: "虚构合同的盖章版今晚能发我吗" });
    db.kvSet("observer.cursor", String(now - 11 * 3600_000));
    const { lark } = fakeLark([{
      message_id: "om_s4a_gap_reply", chat_id: DM, chat_type: "p2p", chat_name: "虚构同事乙",
      sender: { id: OWNER, name: "测试用户", sender_type: "user" }, content: "发你了，看下", msg_type: "text",
      create_time: searchStamp(now - 9 * 3600_000),
    }]);
    await new Observer({ lark, plugin: fakePlugin }).poll();
    assert.equal(one("SELECT sender_kind FROM messages WHERE id='om_s4a_gap_reply'")?.sender_kind, "owner", "his word from the gap is stored");
    assert.equal(one("SELECT state, done_by FROM events WHERE id=?", ev)?.state, "done");
    assert.equal(openAsks().length, 0, "nothing left for the morning report's 等你回");
  } finally { db.close(); }
});

test("only his own words are fetched for the gap: others' old messages are not replayed into triage", async () => {
  const { db } = await ambientHome("s4-replied-gap-others", CONF);
  try {
    db.kvSet("observer.chats_at", String(Date.now()));
    const now = Date.now();
    db.kvSet("observer.cursor", String(now - 20 * 3600_000));
    const { lark, calls } = fakeLark([{
      message_id: "om_s4a_gap_other", chat_id: GROUP, chat_type: "group", chat_name: "虚构项目群",
      sender: { id: PEER, name: "虚构同事乙", sender_type: "user" }, content: "老消息", msg_type: "text",
      create_time: searchStamp(now - 15 * 3600_000),
    }]);
    await new Observer({ lark, plugin: fakePlugin }).poll();
    assert.ok(calls.some((a) => a[1] === "+messages-search" && a.includes("--sender") && a[a.indexOf("--sender") + 1] === OWNER));
    assert.equal(one("SELECT 1 x FROM messages WHERE id='om_s4a_gap_other'"), undefined);
  } finally { db.close(); }
});

test("a failing gap search is logged and the normal window still comes in", async () => {
  const { db } = await ambientHome("s4-replied-gap-fail", CONF);
  try {
    db.kvSet("observer.chats_at", String(Date.now()));
    const now = Date.now();
    db.kvSet("observer.cursor", String(now - 20 * 3600_000));
    const { lark: inner } = fakeLark([{
      message_id: "om_s4a_fresh", chat_id: GROUP, chat_type: "group", chat_name: "虚构项目群",
      sender: { id: PEER, name: "虚构同事乙", sender_type: "user" }, content: "新消息", msg_type: "text",
      create_time: searchStamp(now - 60_000),
    }]);
    const lark: Lark = async (args, ...rest) => {
      if (args.includes("--sender")) throw new Error("fake search outage");
      return inner(args, ...rest);
    };
    await new Observer({ lark, plugin: fakePlugin }).poll();
    assert.equal(one("SELECT triage_status FROM messages WHERE id='om_s4a_fresh'")?.triage_status, "pending");
    assert.ok(Number(db.kvGet("observer.cursor")) >= now, "the cursor still moves on");
  } finally { db.close(); }
});

test("his reply in a thread that grew on a stored group ask closes it", async () => {
  const { db } = await ambientHome("s4-replied-thread", CONF);
  try {
    db.kvSet("observer.chats_at", String(Date.now()));
    const now = Date.now();
    // stored when nobody had replied yet: no thread id on the root
    const ev = seedAsk({ id: "om_s4a_root", chat: GROUP, surface: "feishu:group", ts: now - 40 * 60_000, text: "虚构接口的字段谁来定？" });
    // the talk moved on in the main chat: more than 3 others in between, so a plain word would not count
    for (let i = 0; i < 5; i++) {
      run("INSERT INTO messages(id, surface, chat_id, sender_id, sender_kind, ts, text, raw_json, domain, triage_status) VALUES(?,?,?,?,?,?,?,?,?,?)",
        `om_s4a_noise${i}`, "feishu:group", GROUP, PEER, "other", now - (30 - i) * 60_000, `闲聊 ${i}`, "{}", "work", "done");
    }
    db.kvSet("observer.cursor", String(now - 60_000));
    const { lark, calls } = fakeLark([{
      message_id: "om_s4a_thread_reply", chat_id: GROUP, chat_type: "group", chat_name: "虚构项目群", thread_id: "omt_s4a_thread",
      sender: { id: OWNER, name: "测试用户", sender_type: "user" }, content: "我来定，周五前给", msg_type: "text",
      create_time: searchStamp(now - 30_000),
    }], { om_s4a_root: "omt_s4a_thread" });
    await new Observer({ lark, plugin: fakePlugin }).poll();
    assert.ok(calls.some((a) => a[1] === "+messages-mget"), "the thread's root is looked up");
    assert.equal(one("SELECT thread_id FROM messages WHERE id='om_s4a_root'")?.thread_id, "omt_s4a_thread");
    assert.equal(one("SELECT state, done_by FROM events WHERE id=?", ev)?.state, "done");
  } finally { db.close(); }
});

test("in a DM, quoting another of the peer's lines (one with no event) still answers the open ask", async () => {
  const { db } = await ambientHome("s4-replied-dm-quote", CONF);
  try {
    const now = Date.now();
    seedAsk({ id: "om_s4a_dm_hi", chat: DM, surface: "feishu:p2p", ts: now - 10 * 60_000, text: "在吗", event: false });
    const ev = seedAsk({ id: "om_s4a_dm_ask", chat: DM, surface: "feishu:p2p", ts: now - 9 * 60_000, text: "虚构报表下午能出吗" });
    assert.equal(markReplied(DM, now - 60_000, "om_s4a_dm_hi", { id: "om_s4a_dm_owner" }), 1);
    assert.equal(one("SELECT state FROM events WHERE id=?", ev)?.state, "done");
  } finally { db.close(); }
});

test("in a DM, a word in a thread the ask is not in still answers it; in a group it still does not", async () => {
  const { db } = await ambientHome("s4-replied-dm-thread", CONF);
  try {
    const now = Date.now();
    const dmEv = seedAsk({ id: "om_s4a_dm_ask2", chat: DM, surface: "feishu:p2p", ts: now - 9 * 60_000, text: "虚构周报你看了吗" });
    assert.equal(markReplied(DM, now - 60_000, undefined, { id: "om_s4a_dm_owner2", thread: "omt_s4a_dm_other" }), 1);
    assert.equal(one("SELECT state FROM events WHERE id=?", dmEv)?.state, "done");
    const grpEv = seedAsk({ id: "om_s4a_grp_ask", chat: GROUP, surface: "feishu:group", ts: now - 9 * 60_000, text: "虚构周会改到几点？" });
    assert.equal(markReplied(GROUP, now - 60_000, undefined, { id: "om_s4a_grp_owner", thread: "omt_s4a_grp_other" }), 0);
    assert.equal(one("SELECT state FROM events WHERE id=?", grpEv)?.state, "open", "groups keep the strict rule");
  } finally { db.close(); }
});
