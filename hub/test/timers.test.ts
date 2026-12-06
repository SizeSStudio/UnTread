// W1e timers: the `check` contract, upstream retry, follow-ups and Sentinel's dedupe. Fictional data only.
import { test } from "node:test";
import assert from "node:assert/strict";
import { ambientHome } from "./helpers.ts";
import { all, kvGet, kvSet, one, run } from "../src/db/ambient.ts";
import { Scheduler, addFollowup, cancelFollowup, listFollowups, nextDue, OWNER_LANE, type CheckRunner } from "../src/timers/schedule.ts";
import { classifyUpstream, nextAttempt, parseReset, retryDeadline } from "../src/retry.ts";
import { Sentinel } from "../src/timers/sentinel.ts";
import { setAdminSink } from "../src/notify.ts";
import { localStamp, wallTime } from "../src/time.ts";

const JOBS = "watch:\n  every: day\n  at: \"09:00\"\n  do: event\n  text: 看一眼\n  check: ./has-news\n";
const settle = async () => { for (let i = 0; i < 5; i++) await new Promise((r) => setImmediate(r)); };

async function due(check?: CheckRunner) {
  await ambientHome("timers", { "jobs.yaml": JOBS });
  kvSet("channels.feishu.owner_dm_chat", "oc_dmfake000001");
  const notes: string[] = [];
  setAdminSink((t) => { notes.push(t); });
  const s = new Scheduler({ check });
  s.syncJobs();
  run("UPDATE timers SET due_at=? WHERE kind='schedule'", Date.now() - 1000);
  s.tick();
  await settle();
  const inbox = all("SELECT * FROM inbox WHERE source='job'");
  return { notes, inbox, last: JSON.parse(kvGet("job.watch.last") ?? "null") };
}

test("check: exit 0 and no output → skipped_by_check, no run", async () => {
  const r = await due(async () => ({ code: 0, stdout: "  \n", stderr: "" }));
  assert.equal(r.inbox.length, 0);
  assert.equal(r.last.outcome, "skipped_by_check");
  assert.equal(r.notes.length, 0);
});

test("check: exit 0 with output → the output goes into the run", async () => {
  const r = await due(async (cmd) => ({ code: 0, stdout: `2 new from ${cmd}`, stderr: "" }));
  assert.equal(r.inbox.length, 1);
  const p = JSON.parse(r.inbox[0].payload_json);
  assert.equal(p.check.out, "2 new from ./has-news");
  assert.equal(p.text, "看一眼");
  assert.equal(JSON.parse(r.inbox[0].turn_ctx_json).lane, OWNER_LANE);
});

test("check: any other exit → run anyway with the code and 2 KB of stderr, plus an ops notice", async () => {
  const r = await due(async () => ({ code: 3, stdout: "", stderr: "e".repeat(5000) }));
  assert.equal(r.inbox.length, 1);
  const p = JSON.parse(r.inbox[0].payload_json);
  assert.equal(p.check.broken, true);
  assert.equal(p.check.code, 3);
  assert.equal(p.check.stderr.length, 2048);
  assert.equal(r.notes.length, 1);
  assert.match(r.notes[0]!, /check 坏了.*watch/);
});

test("check: no local node to run it → treated as broken, never run some other way", async () => {
  const r = await due(undefined);
  assert.equal(r.inbox.length, 1);
  assert.equal(JSON.parse(r.inbox[0].payload_json).check.code, -1);
  assert.equal(r.notes.length, 1);
});

test("follow-ups and next due", async () => {
  await ambientHome("followups");
  const id = addFollowup({ lane: "l", turn: { channel: "feishu", lane: "l", surface: "feishu:dm", src: "x", msg_id: "om_q" }, due: Date.now() - 1, note: "问报价", by: "owner" });
  assert.equal(listFollowups("l").length, 1);
  const s = new Scheduler();
  s.tick();
  const row = one("SELECT * FROM inbox WHERE source='timer'")!;
  assert.match(JSON.parse(row.payload_json).text, /问报价/);
  assert.equal(JSON.parse(row.turn_ctx_json).msg_id, undefined, "a reminder doesn't quote the old message");
  assert.equal(cancelFollowup(id), false, "already done");
  const t = nextDue({ every: "week", weekday: 1, at: "08:30", do: "event" }, Date.UTC(2026, 10, 25, 0, 0));   // a Wednesday
  assert.equal(new Date(t!).toISOString(), "2026-11-30T00:30:00.000Z");
});

test("retry: classify, back off, give up at the deadline", () => {
  const now = Date.UTC(2026, 10, 28, 3, 0);
  assert.deepEqual(classifyUpstream("HTTP 529 overloaded"), { kind: "transient" });
  assert.equal(classifyUpstream("budget exhausted for run"), undefined, "our own refusal");
  assert.equal(classifyUpstream("invalid_request_error: bad"), undefined);
  assert.equal(classifyUpstream("You've hit your weekly limit")?.kind, "limit");
  assert.ok(parseReset("resets 11pm (Asia/Singapore)", now)! > now);
  const deadline = retryDeadline(now, now + 3 * 3600_000);
  assert.equal(deadline, now + 2 * 3600_000);
  assert.equal(nextAttempt({ kind: "transient" }, 1, deadline, now), now + 2 * 60_000);
  assert.equal(nextAttempt({ kind: "transient" }, 9, deadline, now), now + 30 * 60_000);
  assert.equal(nextAttempt({ kind: "transient" }, 1, now, now), undefined);
});

test("Sentinel: one alert per finding, security apart from ops, again after recovery", async () => {
  await ambientHome("sentinel");
  const now = Date.now();
  run("INSERT INTO approvals(kind, title, status, ts) VALUES('send','回复客户','pending',?)", now - 3 * 3600_000);
  run("INSERT INTO runs(id, lane, role, status, started) VALUES('r_stuck','l','main','running',?)", now - 30 * 60_000);
  run("INSERT INTO outbox(channel, target_json, payload, status, ts) VALUES('feishu','{}','x','failed',?)", now - 1000);
  kvSet("job.dream.last", JSON.stringify({ at: now - 1000, outcome: "failed", err: "boom" }));
  const sent: [string, string][] = [];
  const s = new Sentinel({ userReady: async () => false, alert: (cat, text) => { sent.push([cat, text]); } });
  await s.tick();
  assert.deepEqual(sent.map(([c]) => c), ["alert_security", "alert_ops"]);
  assert.match(sent[0]![1], /飞书用户授权/);
  for (const w of ["审批 #1", "一轮对话", "没发出去", "dream"]) assert.ok(sent[1]![1].includes(w), w);
  await s.tick();
  assert.equal(sent.length, 2, "no repeat inside the window");
  run("UPDATE approvals SET status='approved'");
  await s.tick();
  assert.ok(!(JSON.parse(kvGet("sentinel.state")!) as Record<string, number>)["appr.1"], "recovered key cleared");
  run("UPDATE approvals SET status='pending'");
  await s.tick();
  assert.equal(sent.length, 3, "fails again → alerts again");
  assert.ok(JSON.parse(kvGet("sentinel.findings")!).length >= 4);
});

const BROKEN = "tidy:\n  every: day\n  at: \"03:00\"\n  do: tidy\nbrief:\n  every: day\n  at: \"08:00\"\n  do: morning\n";
const lastOf = (name: string) => JSON.parse(kvGet(`job.${name}.last`) ?? "null");

test("run now: a failed job is recorded for the jobs page and told once to the admin outlet", async () => {
  await ambientHome("timers-runnow", { "jobs.yaml": BROKEN });
  kvSet("channels.feishu.owner_dm_chat", "oc_dmfake000001");
  const notes: string[] = [];
  setAdminSink((t) => { notes.push(t); });
  const key = `sk-test-${"x".repeat(24)}`;
  let broken = true;
  const s = new Scheduler({
    handlers: { tidy: async () => { if (broken) throw new Error(`虚构的错 ${key}\n第二行`); } },
    texts: { morning: () => { throw new Error("虚构：no such column"); } },
  });
  assert.match(await s.runNow("tidy"), /没跑成/);
  await s.runNow("brief");
  await settle();
  for (const name of ["tidy", "brief"]) assert.equal(lastOf(name).outcome, "failed", name);
  assert.equal(lastOf("tidy").err, "虚构的错 [已打码]", "one line, no keys");
  assert.match(lastOf("brief").err, /no such column/);
  assert.equal(notes.length, 2);
  assert.match(notes[0]!, /定时任务没跑成.*tidy/);
  assert.ok(!notes.join().includes("虚构"), "the notice carries no error text");

  let now = Date.now();
  const sent: string[] = [];
  const sentinel = new Sentinel({ now: () => now, alert: (_c, text) => { sent.push(text); } });
  await sentinel.tick();
  assert.equal(sent.length, 0, "the notice was the alert");
  now += 25 * 3600_000;
  await sentinel.tick();
  assert.equal(sent.length, 1, "still failing a day later");

  broken = false;
  assert.match(await s.runNow("tidy"), /跑完了/);
  assert.equal(lastOf("tidy").outcome, "done");
  assert.equal(lastOf("tidy").err, undefined);
});

test("a job whose text throws on schedule is recorded as failed, with and without a check; the tick survives", async () => {
  for (const check of [false, true]) {
    await ambientHome("timers-broken", { "jobs.yaml": BROKEN + (check ? "  check: ./has-news\n" : "") });
    const missed: string[] = [];
    const s = new Scheduler({
      check: async () => ({ code: 0, stdout: "1 new", stderr: "" }),
      texts: { morning: () => { throw new Error("虚构：no such column"); } },
      hooks: { notRun: (name) => { missed.push(name); } },
    });
    s.syncJobs();
    run("UPDATE timers SET due_at=? WHERE job='brief'", Date.now() - 1000);
    s.tick();
    await settle();
    assert.equal(lastOf("brief").outcome, "failed", `check: ${check}`);
    assert.match(lastOf("brief").err, /no such column/);
    assert.deepEqual(missed, ["brief"]);
    assert.ok(one("SELECT due_at FROM timers WHERE job='brief'")!.due_at > Date.now(), "moved on to the next time");
  }
});

// ───────── Issue #119: active quiet-window deferral for non-urgent scheduled dialogue jobs ─────────

const MIN = 60_000;
const REVIEW_JOBS_YAML = [
  'review_day: { every: day, at: "21:30", do: review_day }',
  'morning: { every: day, at: "08:30", do: morning }',
  'urgent_ping: { every: day, at: "21:30", do: event, text: "虚构紧急提醒", urgent: true }',
  'dream: { every: day, at: "21:30", do: dream }',
  "",
].join("\n");

const deferredOf = (name: string) => JSON.parse(kvGet(`job.${name}.deferred`) ?? "null");
const dueOf = (name: string) => Number(one("SELECT due_at FROM timers WHERE kind='schedule' AND job=? AND status='pending'", name)?.due_at ?? 0);

function addOwnerMsg(lane: string, ts: number, id: string) {
  run(
    "INSERT INTO inbox(lane, kind, source, source_msg_id, payload_json, ts) VALUES(?, 'user', 'feishu', ?, ?, ?)",
    lane, id, JSON.stringify({ owner: true, text: `虚构用户发言 ${id}`, ts }), ts,
  );
  run(
    "INSERT INTO messages(id, surface, sender_kind, ts, text, domain, lane) VALUES(?, 'feishu:dm', 'owner', ?, ?, 'personal', ?)",
    `msg_${id}`, ts, `虚构用户发言 ${id}`, lane,
  );
}

test("#119 quiet period: review_day fires on time when lane is idle; recent chat within 30m adds topic boundary without deferring", async () => {
  await ambientHome("timers-119-quiet", { "jobs.yaml": REVIEW_JOBS_YAML });
  kvSet("channels.feishu.owner_dm_chat", "oc_dmfake000119");
  let now = wallTime(2026, 12, 2, 21, 30);
  const s = new Scheduler({
    now: () => now,
    texts: { review_day: () => "【日复盘】虚构今日事实" },
  });
  s.syncJobs();
  run("UPDATE timers SET due_at=? WHERE job='review_day'", now);
  s.tick();

  const rows = all("SELECT * FROM inbox WHERE source='job' AND source_msg_id LIKE 'review_day:%'");
  assert.equal(rows.length, 1);
  const p = JSON.parse(String(rows[0]!.payload_json));
  assert.equal(p.text, "【日复盘】虚构今日事实", "idle lane keeps clean text with no unnecessary boundary banner");
  assert.equal(p.topic_boundary, undefined);
  assert.equal(lastOf("review_day").outcome, "fired");
  assert.equal(deferredOf("review_day"), null);
  assert.equal(dueOf("review_day"), wallTime(2026, 12, 3, 21, 30));

  // Recent chat 10 min ago (> 5m quiet_minutes, <= 30m recent window): fires on time with topic boundary hint.
  await ambientHome("timers-119-recent", { "jobs.yaml": REVIEW_JOBS_YAML });
  kvSet("channels.feishu.owner_dm_chat", "oc_dmfake000119");
  now = wallTime(2026, 12, 2, 21, 30);
  addOwnerMsg(OWNER_LANE, now - 10 * MIN, "m_10m_ago");
  const s2 = new Scheduler({
    now: () => now,
    texts: { review_day: () => "【日复盘】虚构今日事实" },
  });
  s2.syncJobs();
  run("UPDATE timers SET due_at=? WHERE job='review_day'", now);
  s2.tick();

  const rows2 = all("SELECT * FROM inbox WHERE source='job' AND source_msg_id LIKE 'review_day:%'");
  assert.equal(rows2.length, 1);
  const p2 = JSON.parse(String(rows2[0]!.payload_json));
  assert.match(p2.text, /话题边界提示/);
  assert.match(p2.text, /避免串台/);
  assert.equal(p2.topic_boundary.deferred, false);
  assert.equal(lastOf("review_day").outcome, "fired");
});

test("#119 active period: recent owner message, finished run, or running run defers non-urgent dialogue job with auditable state", async () => {
  await ambientHome("timers-119-active", { "jobs.yaml": REVIEW_JOBS_YAML });
  kvSet("channels.feishu.owner_dm_chat", "oc_dmfake000119");
  const origDue = wallTime(2026, 12, 2, 21, 30);
  let now = origDue;
  const notRuns: Array<{ name: string; due: number; why: string }> = [];
  let dreamRan = 0;

  // Reproduce #119: owner wrote at 21:27, run finished at 21:28, review_day due at 21:30.
  addOwnerMsg(OWNER_LANE, origDue - 3 * MIN, "m_2127");
  run(
    "INSERT INTO runs(id, lane, role, status, started, ended) VALUES('r_prev', ?, 'main', 'done', ?, ?)",
    OWNER_LANE, origDue - 3 * MIN, origDue - 2 * MIN,
  );

  const s = new Scheduler({
    now: () => now,
    texts: { review_day: () => "【日复盘】虚构今日事实" },
    handlers: { dream: async () => { dreamRan++; } },
    hooks: { notRun: (name, _j, due, why) => { notRuns.push({ name, due, why }); } },
  });
  s.syncJobs();
  run("UPDATE timers SET due_at=? WHERE job IN ('review_day', 'urgent_ping', 'dream')", origDue);
  s.tick();
  await settle();

  // review_day deferred to lastActive (21:28) + 5m = 21:33; NOT pushed to tomorrow, NOT fired, NOT notRun.
  assert.equal(all("SELECT * FROM inbox WHERE source_msg_id LIKE 'review_day:%'").length, 0);
  assert.equal(notRuns.length, 0);
  const expectedUntil = origDue + 3 * MIN; // 21:33
  assert.equal(dueOf("review_day"), expectedUntil);
  assert.deepEqual(deferredOf("review_day"), {
    orig_due: origDue,
    deferred_until: expectedUntil,
    count: 1,
    reason: `因会话刚活跃，推迟至 ${localStamp(expectedUntil).slice(11, 16)} 触发`,
    lane: OWNER_LANE,
    last_active: origDue - 2 * MIN,
  });
  const last = lastOf("review_day");
  assert.equal(last.outcome, "deferred");
  assert.equal(last.orig_due, origDue);
  assert.equal(last.deferred_until, expectedUntil);
  assert.equal(last.deferred_count, 1);
  assert.equal(last.reason, `因会话刚活跃，推迟至 ${localStamp(expectedUntil).slice(11, 16)} 触发`);

  // Background code handler (`dream`) and explicit `urgent: true` event job still fire on time!
  assert.equal(dreamRan, 1, "code handler is unaffected by dialogue quiet window");
  assert.equal(all("SELECT * FROM inbox WHERE source_msg_id LIKE 'urgent_ping:%'").length, 1, "urgent event fires immediately");

  // At 21:33, a run is actively running on OWNER_LANE -> deferred again by quiet_minutes (to 21:38).
  now = expectedUntil;
  run("INSERT INTO runs(id, lane, role, status, started) VALUES('r_live', ?, 'main', 'running', ?)", OWNER_LANE, now - 30_000);
  s.tick();
  assert.equal(all("SELECT * FROM inbox WHERE source_msg_id LIKE 'review_day:%'").length, 0);
  const until2 = now + 5 * MIN; // 21:38
  assert.equal(dueOf("review_day"), until2);
  assert.equal(lastOf("review_day").outcome, "deferred");
  assert.equal(lastOf("review_day").deferred_count, 2);
  assert.match(lastOf("review_day").reason, /因会话正在进行中，推迟至 21:38 触发/);
});

test("#119 auto-fires after quiet window even when total deferral exceeds 15m GRACE_MS (never misclassified as missed)", async () => {
  await ambientHome("timers-119-grace", { "jobs.yaml": REVIEW_JOBS_YAML });
  kvSet("channels.feishu.owner_dm_chat", "oc_dmfake000119");
  const origDue = wallTime(2026, 12, 2, 21, 30);
  let now = origDue;
  const notRuns: string[] = [];
  const s = new Scheduler({
    now: () => now,
    texts: { review_day: () => "【日复盘】虚构今日事实" },
    hooks: { notRun: (name) => { notRuns.push(name); } },
  });
  s.syncJobs();
  run("UPDATE timers SET due_at=? WHERE job='review_day'", origDue);

  // Sustained intermittent chat pushes deferral past 15m GRACE_MS (21:30 -> 21:33 -> 21:37 -> 21:41 -> 21:45 -> 21:49).
  const chats = [28, 32, 36, 40, 44]; // minutes past 21:00
  for (let i = 0; i < chats.length; i++) {
    const msgAt = wallTime(2026, 12, 2, 21, chats[i]!);
    addOwnerMsg(OWNER_LANE, msgAt, `m_${i}`);
    now = i === 0 ? origDue : dueOf("review_day");
    s.tick();
    assert.equal(lastOf("review_day").outcome, "deferred", `step ${i} must defer`);
    assert.equal(all("SELECT * FROM inbox WHERE source_msg_id LIKE 'review_day:%'").length, 0);
  }
  const finalDue = dueOf("review_day"); // 21:49 (19 min after origDue, > 15m GRACE_MS)
  assert.equal(finalDue, wallTime(2026, 12, 2, 21, 49));
  assert.ok(finalDue - origDue > 15 * MIN, "total deferral exceeds GRACE_MS");

  // Quiet window satisfied at 21:49 -> auto-fires without being marked missed!
  now = finalDue;
  s.tick();
  assert.deepEqual(notRuns, [], "must not be misclassified as missed");
  const rows = all("SELECT * FROM inbox WHERE source_msg_id LIKE 'review_day:%'");
  assert.equal(rows.length, 1);
  assert.equal(rows[0]!.source_msg_id, `review_day:${origDue}`);
  const p = JSON.parse(String(rows[0]!.payload_json));
  assert.match(p.text, /话题边界提示/);
  assert.match(p.text, /21:30/);
  assert.match(p.text, /避免串台/);
  assert.equal(p.topic_boundary.deferred, true);
  assert.equal(p.topic_boundary.orig_due, origDue);
  assert.equal(p.topic_boundary.deferred_count, 5);
  assert.equal(deferredOf("review_day"), null, "deferred state cleared after firing");
  assert.equal(lastOf("review_day").outcome, "fired");
  assert.equal(lastOf("review_day").orig_due, origDue);
  assert.equal(lastOf("review_day").deferred_count, 5);
  assert.equal(lastOf("review_day").deferred_ms, 19 * MIN);
  assert.equal(dueOf("review_day"), wallTime(2026, 12, 3, 21, 30), "advances to next day after firing");
});

test("#119 max_delay_minutes ceiling: fires with topic-switch hint if idle, skips cleanly if run still executing, skips if crossed into night", async () => {
  // Case A: Reached max_delay_minutes (custom 20m) with recent message (2m ago) but NO running run -> fires at ceiling.
  await ambientHome("timers-119-max-fire", {
    "jobs.yaml": REVIEW_JOBS_YAML,
    "gate.yaml": "push:\n  quiet_minutes: 6\n  max_delay_minutes: 20\n",
  });
  kvSet("channels.feishu.owner_dm_chat", "oc_dmfake000119");
  const origDue = wallTime(2026, 12, 2, 21, 30);
  let now = origDue;
  addOwnerMsg(OWNER_LANE, origDue - MIN, "m_a1");
  const sA = new Scheduler({ now: () => now, texts: { review_day: () => "【日复盘】虚构事实A" } });
  sA.syncJobs();
  run("UPDATE timers SET due_at=? WHERE job='review_day'", origDue);
  sA.tick();
  assert.equal(dueOf("review_day"), origDue + 5 * MIN, "respects custom quiet_minutes=6 (21:29 + 6m = 21:35)");

  // Keep chatting right before ceiling (21:48), then reach ceiling 21:50 (origDue + 20m).
  addOwnerMsg(OWNER_LANE, origDue + 18 * MIN, "m_a2");
  now = origDue + 20 * MIN;
  sA.tick();
  const rowsA = all("SELECT * FROM inbox WHERE source_msg_id LIKE 'review_day:%'");
  assert.equal(rowsA.length, 1, "fires deterministically at max_delay_minutes ceiling when no run is executing");
  const pA = JSON.parse(String(rowsA[0]!.payload_json));
  assert.match(pA.text, /已达最大推迟上限/);
  assert.equal(pA.topic_boundary.max_delay_reached, true);
  assert.equal(deferredOf("review_day"), null);
  assert.equal(lastOf("review_day").outcome, "fired");
  assert.equal(lastOf("review_day").max_delay_reached, true);
  assert.equal(dueOf("review_day"), wallTime(2026, 12, 3, 21, 30));

  // Case B: Reached max_delay_minutes while a run is STILL running -> deterministic deferred_expired + notRun, no collision.
  await ambientHome("timers-119-max-busy", {
    "jobs.yaml": REVIEW_JOBS_YAML,
    "gate.yaml": "push:\n  quiet_minutes: 5\n  max_delay_minutes: 20\n",
  });
  kvSet("channels.feishu.owner_dm_chat", "oc_dmfake000119");
  now = origDue;
  run("INSERT INTO runs(id, lane, role, status, started) VALUES('r_long', ?, 'main', 'running', ?)", OWNER_LANE, origDue - MIN);
  const notRunsB: Array<{ due: number; why: string }> = [];
  const sB = new Scheduler({
    now: () => now,
    texts: { review_day: () => "【日复盘】虚构事实B" },
    hooks: { notRun: (_n, _j, due, why) => { notRunsB.push({ due, why }); } },
  });
  sB.syncJobs();
  run("UPDATE timers SET due_at=? WHERE job='review_day'", origDue);
  sB.tick();
  assert.equal(lastOf("review_day").outcome, "deferred");

  now = origDue + 20 * MIN;
  sB.tick();
  assert.equal(all("SELECT * FROM inbox WHERE source_msg_id LIKE 'review_day:%'").length, 0, "does not collide with active running run at ceiling");
  assert.equal(lastOf("review_day").outcome, "deferred_expired");
  assert.equal(lastOf("review_day").max_delay_reached, true);
  assert.equal(deferredOf("review_day"), null);
  assert.equal(notRunsB.length, 1);
  assert.equal(notRunsB[0]!.due, origDue);
  assert.equal(dueOf("review_day"), wallTime(2026, 12, 3, 21, 30));

  // Case C: Deferral crosses into night quiet boundary (22:30) -> deterministic deferred_night + notRun.
  await ambientHome("timers-119-night", {
    "jobs.yaml": 'review_day: { every: day, at: "22:25", do: review_day }\n',
    "gate.yaml": 'push:\n  quiet_minutes: 5\n  max_delay_minutes: 30\n  night: { from: "22:30", to: "08:00", awake_minutes: 30 }\n',
  });
  kvSet("channels.feishu.owner_dm_chat", "oc_dmfake000119");
  const lateOrig = wallTime(2026, 12, 2, 22, 25);
  now = lateOrig;
  addOwnerMsg(OWNER_LANE, wallTime(2026, 12, 2, 22, 24), "m_c1");
  const notRunsC: Array<{ due: number; why: string }> = [];
  const sC = new Scheduler({
    now: () => now,
    texts: { review_day: () => "【日复盘】虚构事实C" },
    hooks: { notRun: (_n, _j, due, why) => { notRunsC.push({ due, why }); } },
  });
  sC.syncJobs();
  run("UPDATE timers SET due_at=? WHERE job='review_day'", lateOrig);
  sC.tick();
  assert.equal(dueOf("review_day"), wallTime(2026, 12, 2, 22, 29));

  addOwnerMsg(OWNER_LANE, wallTime(2026, 12, 2, 22, 28), "m_c2");
  now = wallTime(2026, 12, 2, 22, 29);
  sC.tick();
  assert.equal(dueOf("review_day"), wallTime(2026, 12, 2, 22, 33));

  now = wallTime(2026, 12, 2, 22, 33);
  sC.tick();
  assert.equal(all("SELECT * FROM inbox WHERE source_msg_id LIKE 'review_day:%'").length, 0);
  assert.equal(lastOf("review_day").outcome, "deferred_night");
  assert.match(lastOf("review_day").reason, /夜间静默/);
  assert.equal(deferredOf("review_day"), null);
  assert.equal(notRunsC.length, 1);
  assert.equal(notRunsC[0]!.due, lateOrig);
  assert.equal(dueOf("review_day"), wallTime(2026, 12, 3, 22, 25));
});

test("#119 morning job respects quiet window and defers until quiet", async () => {
  await ambientHome("timers-119-morning", { "jobs.yaml": REVIEW_JOBS_YAML });
  kvSet("channels.feishu.owner_dm_chat", "oc_dmfake000119");
  const origDue = wallTime(2026, 12, 3, 8, 30);
  let now = origDue;
  addOwnerMsg(OWNER_LANE, origDue - 2 * MIN, "m_morning");
  const s = new Scheduler({
    now: () => now,
    texts: { morning: () => "【早报】虚构早报内容" },
  });
  s.syncJobs();
  run("UPDATE timers SET due_at=? WHERE job='morning'", origDue);
  s.tick();
  assert.equal(all("SELECT * FROM inbox WHERE source_msg_id LIKE 'morning:%'").length, 0);
  assert.equal(dueOf("morning"), origDue + 3 * MIN);
  assert.equal(lastOf("morning").outcome, "deferred");

  now = origDue + 3 * MIN;
  s.tick();
  const rows = all("SELECT * FROM inbox WHERE source_msg_id LIKE 'morning:%'");
  assert.equal(rows.length, 1);
  assert.match(JSON.parse(String(rows[0]!.payload_json)).text, /话题边界提示/);
  assert.equal(lastOf("morning").outcome, "fired");
});

test("Sentinel.tick() re-entrancy guard prevents overlapping ticks from double-alerting or clobbering sentinel.state", async () => {
  await ambientHome("sentinel-reentrancy");
  const now = Date.now();
  run("INSERT INTO outbox(channel, target_json, payload, status, ts) VALUES('feishu','{}','x','failed',?)", now - 1000);

  let probeCalls = 0;
  let releaseProbe!: () => void;
  const probeEntered = new Promise<void>((r) => {
    // resolved on first probe entry
    releaseProbe = r;
  });
  let unblockProbe!: () => void;
  const probeWait = new Promise<void>((r) => { unblockProbe = r; });

  const sent: Array<[string, string]> = [];
  const s = new Sentinel({
    now: () => now,
    userReady: async () => {
      probeCalls += 1;
      releaseProbe();
      await probeWait;
      return false;
    },
    alert: (cat, text) => { sent.push([cat, text]); },
  });

  // Fire three overlapping ticks while the first tick is awaiting userReady()
  const p1 = s.tick();
  await probeEntered;
  const p2 = s.tick();
  const p3 = s.tick();
  unblockProbe();
  await Promise.all([p1, p2, p3]);

  assert.equal(probeCalls, 1, "overlapping ticks must share the in-flight tick instead of re-entering checks()");
  assert.deepEqual(sent.map(([c]) => c), ["alert_security", "alert_ops"], "each category alerted exactly once");

  // After completion, a subsequent tick executes cleanly (lock released)
  await s.tick();
  assert.equal(probeCalls, 2);
  assert.equal(sent.length, 2, "state persisted cleanly so no duplicate alerts on next tick");
});

