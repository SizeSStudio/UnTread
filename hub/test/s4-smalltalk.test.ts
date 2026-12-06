// S4 regression: two people trading pleasantries must not turn into a tracked matter. Fictional rewrite of the
// complaint: greetings and thanks in a group, the model read them as an ask / something to watch, the event stayed
// open, and auto-tidy made a matter of it.
import { test } from "node:test";
import assert from "node:assert/strict";
import { ambientHome } from "./helpers.ts";
import { all, run } from "../src/db/ambient.ts";
import { Triage } from "../src/triage/triage.ts";
import { isBroadcastNoiseEvent, isSmallTalk, openAsks } from "../src/ledgers/events.ts";
import { setLedgerComplete } from "../src/ledgers/model.ts";
import { runTidy } from "../src/ledgers/tidy.ts";
import { setQuiet } from "../src/log.ts";

setQuiet(true);

const OWNER = "ou_ownerfake_s4c";
const GROUP = "oc_groupfake_s4c";
const CONF = {
  "people.yaml": `owner:\n  name: 测试用户\n  ids:\n    feishu: ${OWNER}\n`,
  "channels.yaml": "feishu:\n  mode: shadow\n",
  "groups.yaml": "reviewed: true\ndefault: always\n",
  "gate.yaml": "attention:\n  wait_minutes: 0\n  escalate_wait_minutes: 0\n",
  "sources.yaml": "feishu:\n  draft:\n    group: false\n    dm: false\n",
};

function groupMsg(id: string, sender: string, name: string, text: string, ts: number, mentions: string[] = []) {
  run(`INSERT INTO messages(id, surface, chat_id, sender_id, sender_kind, ts, text, raw_json, domain, triage_status)
       VALUES(?,?,?,?,?,?,?,?,?,?)`, id, "feishu:group", GROUP, sender, "other", ts, text,
  JSON.stringify({ chat_name: "虚构闲聊群", sender_name: name, mentions }), "work", "pending");
}

test("what counts as small talk", () => {
  for (const t of ["你好", "在吗？", "哈哈哈", "[微笑]", "谢谢！", "好的👍", "收到", "早", "晚安~", "辛苦了", "@测试用户 在吗", "嗯嗯", "👍"]) {
    assert.equal(isSmallTalk(t), true, t);
  }
  for (const t of ["在吗，合同今天能发吗", "早上的会改到几点", "好的，我周五前把报价给你", "谢谢，另外数据表还缺一列", "收到，下午三点评审", "", "?"]) {
    assert.equal(isSmallTalk(t), false, t);
  }
});

test("three greetings between two others make no open ask, no matter, even when the model calls them an ask", async () => {
  const { db } = await ambientHome("s4-smalltalk-group", CONF);
  try {
    const now = Date.now();
    groupMsg("om_s4c_hi1", "ou_peerfake_s4c1", "虚构同事甲", "早上好呀", now - 5 * 60_000);
    groupMsg("om_s4c_hi2", "ou_peerfake_s4c2", "虚构同事乙", "早！哈哈", now - 4 * 60_000);
    groupMsg("om_s4c_hi3", "ou_peerfake_s4c1", "虚构同事甲", "[微笑]", now - 3 * 60_000);
    const notices: string[] = [];
    const triage = new Triage({
      complete: async () => ({
        items: [0, 1, 2].map((i) => ({ i, action: "notify", why: "同事在打招呼" })),
        events: [
          { from: [0, 1], kind: "ask", level: "reply", sum: "同事们互相问早", topic: "早间问候" },
          { from: [2], kind: "info", level: "watch", sum: "同事发了个表情", topic: "早间问候" },
        ],
      }),
      notice: (text) => { notices.push(text); },
    });
    await triage.tick();
    const evs = all("SELECT * FROM events WHERE place_id=?", GROUP);
    assert.ok(evs.length, "the events are still recorded (for the timeline)");
    for (const e of evs) {
      assert.equal(e.level, "fyi", `${e.summary}: small talk waits on nobody`);
      assert.notEqual(e.state, "open");
      assert.equal(isBroadcastNoiseEvent(e), true, "auto-tidy skips it");
    }
    assert.equal(openAsks().length, 0, "nothing for the morning's 等你回");
    // auto-tidy, with the model down so its rules decide: nothing to make a matter of
    setLedgerComplete(async () => { throw new Error("fake model outage"); });
    const res = await runTidy({ reason: "manual", windowDays: 14, forceModel: true });
    assert.equal(res.created_matters, 0);
    assert.equal(all("SELECT id FROM matters").length, 0);
  } finally { setLedgerComplete(undefined); db.close(); }
});

test("a greeting with a real ask in the same event is still an ask", async () => {
  const { db } = await ambientHome("s4-smalltalk-mixed", CONF);
  try {
    const now = Date.now();
    groupMsg("om_s4c_mix1", "ou_peerfake_s4c1", "虚构同事甲", "@测试用户 在吗", now - 3 * 60_000, [OWNER]);
    groupMsg("om_s4c_mix2", "ou_peerfake_s4c1", "虚构同事甲", "@测试用户 虚构合同今天能盖章吗", now - 2 * 60_000, [OWNER]);
    const triage = new Triage({
      complete: async () => ({
        items: [0, 1].map((i) => ({ i, action: "notify", why: "同事问合同" })),
        events: [{ from: [0, 1], kind: "ask", level: "reply", sum: "同事问虚构合同今天能否盖章" }],
      }),
      notice: () => {},
    });
    await triage.tick();
    const e = all("SELECT * FROM events WHERE place_id=?", GROUP);
    assert.equal(e.length, 1);
    assert.equal(e[0]!.level, "reply");
    assert.equal(e[0]!.state, "open");
  } finally { db.close(); }
});
