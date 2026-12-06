// S4 regression: a daily push that fell due while the hub was down / the Mac asleep is sent once on recovery, marked
// 「补发」, never twice for the same day. Fictional rewrite of the complaint: the morning 日运 push was missed twice
// because a job more than 15 minutes late was only recorded as `missed`.
import { test } from "node:test";
import assert from "node:assert/strict";
import { ambientHome } from "./helpers.ts";
import { all, kvGet, kvSet, one, run } from "../src/db/ambient.ts";
import { Scheduler } from "../src/timers/schedule.ts";
import { parseLocal } from "../src/time.ts";
import { setQuiet } from "../src/log.ts";

setQuiet(true);

const JOBS = "daily_fortune:\n  every: day\n  at: \"07:50\"\n  do: event\n  text: 今天的日运（虚构）\n"
  + "daily_ledger:\n  every: day\n  at: \"07:40\"\n  do: ledger\n"
  + "evening_note:\n  every: day\n  at: \"21:30\"\n  do: event\n  text: 晚间小结（虚构）\n";
const settle = async () => { for (let i = 0; i < 5; i++) await new Promise((r) => setImmediate(r)); };
const at = (s: string) => parseLocal(s)!;
const lastOf = (name: string) => JSON.parse(kvGet(`job.${name}.last`) ?? "null");
const inboxOf = (name: string) => all("SELECT * FROM inbox WHERE source='job' AND source_msg_id LIKE ?", `${name}:%`);

async function scheduler(tag: string, nowStr: string) {
  await ambientHome(tag, { "jobs.yaml": JOBS });
  kvSet("channels.feishu.owner_dm_chat", "oc_dmfake_s4d");
  let now = at(nowStr);
  const notRun: { name: string; why: string }[] = [];
  const handled: string[] = [];
  const s = new Scheduler({
    now: () => now,
    handlers: { ledger: async (name) => { handled.push(name); } },
    hooks: { notRun: (name, _j, _d, why) => { notRun.push({ name, why }); } },
  });
  s.syncJobs();
  return { s, notRun, handled, setNow: (v: string) => { now = at(v); }, setDue: (job: string, v: string) => run("UPDATE timers SET due_at=? WHERE job=?", at(v), job) };
}

test("a push due while the hub was down goes out once on recovery, marked 补发, and never twice for that day", async () => {
  const { s, notRun, setDue } = await scheduler("s4-catchup-once", "2026-12-04 10:20");
  setDue("daily_fortune", "2026-12-04 07:50");   // the lid was closed from 07:30 to 10:20
  s.tick();
  await settle();
  const rows = inboxOf("daily_fortune");
  assert.equal(rows.length, 1, "sent once");
  assert.equal(rows[0]!.source_msg_id, `daily_fortune:${at("2026-12-04 07:50")}`, "keyed to the period it belongs to");
  const text = String(JSON.parse(rows[0]!.payload_json).text);
  assert.match(text, /补发/);
  assert.match(text, /07:50/);
  assert.match(text, /今天的日运/);
  assert.equal(lastOf("daily_fortune").outcome, "fired");
  assert.equal(lastOf("daily_fortune").catchup, true);
  assert.equal(one("SELECT due_at FROM timers WHERE job='daily_fortune'")!.due_at, at("2026-12-05 07:50"), "moved on to tomorrow");
  assert.equal(notRun.filter((n) => n.name === "daily_fortune").length, 0);
  // a second tick, and even the same period coming round again (a crash before the timer moved on): still once
  s.tick();
  setDue("daily_fortune", "2026-12-04 07:50");
  s.tick();
  await settle();
  assert.equal(inboxOf("daily_fortune").length, 1, "never twice for the same day");
});

test("down for days: only the latest day is caught up, the older ones stay missed", async () => {
  const { s, setDue } = await scheduler("s4-catchup-days", "2026-12-04 08:20");
  setDue("daily_fortune", "2026-12-01 07:50");
  s.tick();
  await settle();
  const rows = inboxOf("daily_fortune");
  assert.equal(rows.length, 1);
  assert.equal(rows[0]!.source_msg_id, `daily_fortune:${at("2026-12-04 07:50")}`);
  assert.match(String(JSON.parse(rows[0]!.payload_json).text), /补发/);
});

test("too late to matter (over 12 hours) is still recorded missed, not sent", async () => {
  const { s, notRun, setDue } = await scheduler("s4-catchup-stale", "2026-12-04 20:10");
  setDue("daily_fortune", "2026-12-04 07:50");
  s.tick();
  await settle();
  assert.equal(inboxOf("daily_fortune").length, 0);
  assert.equal(lastOf("daily_fortune").outcome, "missed");
  assert.equal(notRun.filter((n) => n.name === "daily_fortune").length, 1);
});

test("a catch-up that would land in the night quiet window stays missed", async () => {
  const { s, setDue } = await scheduler("s4-catchup-night", "2026-12-04 23:10");
  setDue("evening_note", "2026-12-04 21:30");
  s.tick();
  await settle();
  assert.equal(inboxOf("evening_note").length, 0);
  assert.equal(lastOf("evening_note").outcome, "missed");
});

test("on time (within 15 minutes) is not labelled 补发", async () => {
  const { s, setDue } = await scheduler("s4-catchup-ontime", "2026-12-04 07:55");
  setDue("daily_fortune", "2026-12-04 07:50");
  s.tick();
  await settle();
  const rows = inboxOf("daily_fortune");
  assert.equal(rows.length, 1);
  assert.doesNotMatch(String(JSON.parse(rows[0]!.payload_json).text), /补发/);
  assert.notEqual(lastOf("daily_fortune").catchup, true);
});

test("a code-handler job is caught up once too, and its record says so", async () => {
  const { s, handled, setDue } = await scheduler("s4-catchup-handler", "2026-12-04 09:00");
  setDue("daily_ledger", "2026-12-04 07:40");
  s.tick();
  await settle();
  assert.deepEqual(handled, ["daily_ledger"]);
  assert.equal(lastOf("daily_ledger").outcome, "done");
  assert.equal(lastOf("daily_ledger").catchup, true);
  s.tick();
  await settle();
  assert.deepEqual(handled, ["daily_ledger"], "not again");
});
