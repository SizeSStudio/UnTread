// W6a `sbot import` (09 「sbot import」「演练和对账」): a fictional old db and old home (import-fixture.ts), a fake
// Feishu, a fake model behind the hub's own proxy. What must hold:
//   - nothing is said to anyone: outbox and push_queue stay at 0 rows, no approval, no inbox row, no send on any channel,
//     although the history has asks to me, my replies and the bot's approval cards
//   - the old db copy is read only (same bytes, no -wal/-shm/-journal next to it); a WAL copy is refused
//   - a run killed in the middle, or one with a chat that failed to read, ends the same as a clean run when re-run
//   - plan's estimate over import.max_usd stops run unless --accept-cost covers it
//   - verify's numbers
import { test } from "node:test";
import assert from "node:assert/strict";
import { spawn, type ChildProcess } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { fakeChannel, until, w1dHome } from "./w1d-helpers.ts";
import { fakeLlm, fakeModelsYaml, type FakeLlm, type Step } from "./fake-llm.ts";
import { ambientHome } from "./helpers.ts";
import type { Home } from "../src/home.ts";
import { boot, sentinelAlert, type Hub } from "../src/main.ts";
import { Sentinel } from "../src/timers/sentinel.ts";
import { adminRequest } from "../src/admin-socket.ts";
import { registerChannel, unregisterChannel } from "../src/channels/registry.ts";
import { enqueue as outboxEnqueue, Outbox } from "../src/outbox.ts";
import { enqueue as pushEnqueue } from "../src/push/queue.ts";
import { submitApproval } from "../src/approvals.ts";
import { ingest } from "../src/inbox.ts";
import * as notify from "../src/notify.ts";
import { proxyCall } from "../src/triage/complete.ts";
import { run as cli } from "../src/cli.ts";
import { IMPORT_RUN, IMPORT_SRC, QuietViolation, heldNotices, assertLarkAllowed, importActive, isQuiet, readOnlyBot, readOnlyLark, runQuiet } from "../src/import/quiet.ts";
import { OldDb } from "../src/import/old-db.ts";
import { currentRun, TOKENS_PER_MESSAGE, type Plan, type RunState, type Verify } from "../src/import/run.ts";
import type { ImportIo } from "../src/import/cli.ts";
import { ADMIN, BOTDM, CONF, DAY, GROUP, HISTORY, OWNER, OTHER, P2P, QUIET, T0, botChats, fakeMail, fakeReader, oldFixture, sortingAnswer, userChats, userOf, type FakeFeishu } from "./import-fixture.ts";

process.env.SBOT_LARK_CLI = "/nonexistent/sbot-test-lark-cli";   // never the real lark-cli, whatever the machine has

const P = "/api/v1/admin/import";
const sha = (f: string) => createHash("sha256").update(readFileSync(f)).digest("hex");
const sidecars = (db: string) => readdirSync(dirname(db)).filter((f) => f.startsWith(`${db.split("/").pop()}-`));

// ───────── a booted hub with the fakes ─────────

interface Rig { h: Home; hub: Hub; llm: FakeLlm; fake: ReturnType<typeof fakeChannel>; user: FakeFeishu; bot: FakeFeishu; mail: ReturnType<typeof fakeMail>; old: ReturnType<typeof oldFixture>; close(): Promise<void> }

async function rig(tag: string, o: { models?: (port: number) => string; respond?: (body: any, n: number) => Step } = {}): Promise<Rig> {
  const llm = await fakeLlm(o.respond ?? ((b) => ({ text: sortingAnswer(userOf(b)) })));
  const h = await w1dHome(tag, { port: llm.port, files: { ...CONF, ...(o.models ? { "models.yaml": o.models(llm.port) } : {}) } });
  process.env.SBOT_HOME = h.root;
  const fake = fakeChannel("fake");
  registerChannel(fake);
  const user = fakeReader("user", userChats), bot = fakeReader("bot", botChats), mail = fakeMail();
  let hub: Hub | undefined;
  hub = await boot(h, { proxyPort: 0, importDeps: (pb) => async () => ({ user, bot, mail, call: proxyCall(hub!.db, pb, 30_000, IMPORT_RUN) }) });
  // what boot itself says (the seed notice) goes out first; the import is measured from an empty outbox and push_queue
  await new Promise((r) => setTimeout(r, 300));
  await until(() => !hub!.db.one("SELECT 1 FROM outbox WHERE status IN ('queued','sending','streaming')"), 5_000, "boot's own notices out");
  hub.db.run("DELETE FROM outbox");
  hub.db.run("DELETE FROM push_queue");
  fake.sent.length = 0;
  const old = oldFixture();
  return { h, hub, llm, fake, user, bot, mail, old, close: async () => { await hub!.close(); unregisterChannel("fake"); await llm.close(); } };
}

const api = async (h: Home, method: "GET" | "POST", path: string, body?: unknown) => adminRequest(h.run, method, `${P}${path}`, body);
const body = (r: Rig, more: Record<string, unknown> = {}) => ({ old_db: r.old.oldDb, old_home: r.old.oldHome, ...more });

async function planAndRun(r: Rig, more: Record<string, unknown> = {}): Promise<RunState> {
  const p = await api(r.h, "POST", "/plan", body(r, more.days ? { days: more.days } : {}));
  assert.equal(p.status, 200, JSON.stringify(p.body));
  const s = await api(r.h, "POST", "/run", body(r, more));
  assert.equal(s.status, 200, JSON.stringify(s.body));
  // a run with nothing left to do can be over before the answer arrives: then its final state is in kv
  return (await currentRun()) ?? JSON.parse(r.hub.db.kvGet("import.run")!);
}

/** the data an import leaves, without ids or wall-clock times; `full` adds what sorting decided per message */
function snapshot(raw: (sql: string) => Record<string, unknown>[], full = true) {
  const q = (sql: string) => raw(sql).map((r) => ({ ...r }));   // node:sqlite rows have a null prototype
  const n =(sql: string) => Number(q(sql)[0]?.n ?? 0);
  return {
    messages: q(`SELECT chat_id, surface, sender_kind, triage_status${full ? ", triage_action, attn" : ""}, COUNT(*) n FROM messages GROUP BY 1,2,3,4${full ? ",5,6" : ""} ORDER BY 1,2,3,4${full ? ",5,6" : ""}`),
    first_ts: q("SELECT id, ts FROM messages WHERE id IN ('om_imp_g1','om_imp_d2','src:mail:mail_imp_2') ORDER BY id"),
    events: q("SELECT source, ref, kind, level, state FROM events ORDER BY source, ref"),
    matters: n("SELECT COUNT(*) n FROM matters"),
    life_notes: q("SELECT ts, text, domain, matter_id, people_json, src FROM life_notes ORDER BY ts"),
    followups: q("SELECT lane, note, status, created_by, run_id, turn_json FROM timers WHERE kind='followup' ORDER BY id"),
    imports: q("SELECT origin, status FROM imports ORDER BY id"),
    task_seq: q("SELECT v FROM kv WHERE k='task.seq'"),
    id_floors: q("SELECT name, seq FROM sqlite_sequence WHERE name IN ('approvals','outbox') ORDER BY name"),
    outbox: n("SELECT COUNT(*) n FROM outbox"), push_queue: n("SELECT COUNT(*) n FROM push_queue"),
    approvals: n("SELECT COUNT(*) n FROM approvals"), inbox: n("SELECT COUNT(*) n FROM inbox"),
  };
}
let cleanSnap: ReturnType<typeof snapshot> | undefined;
let cleanCore: ReturnType<typeof snapshot> | undefined;

// ───────── quiet.ts ─────────

test("quiet: every send path refuses inside an import run, and anything labelled system@import refuses outside it", async () => {
  const { db } = await ambientHome("imp-quiet", CONF);
  const fake = fakeChannel("fake");
  registerChannel(fake);
  const heard: string[] = [];
  notify.setAdminSink((t) => { heard.push(t); });
  try {
    const sends: [string, () => unknown][] = [
      ["outbox", () => outboxEnqueue(db, { channel: "fake", target: {}, payload: "你好" })],
      ["push", () => db.tx(() => pushEnqueue(db, { cat: "notice", ref: "x:1", text: "一句" }))],
      ["approval", () => submitApproval(db, { kind: "send" } as any)],
      ["inbox", () => ingest(db, { lane: "client:main", kind: "user", source: "client", source_msg_id: "q1", payload: { text: "hi" } })],
    ];
    await runQuiet(async () => {
      assert.ok(isQuiet() && importActive());
      for (const [what, f] of sends) assert.throws(f, QuietViolation, what);
      // what the import started keeps the label across awaits and timers
      await new Promise((r) => setTimeout(r, 5));
      assert.throws(sends[0]![1], QuietViolation, "after a timer");
      await notify.admin("导入时的管理通知");
      assert.throws(() => assertLarkAllowed(["im", "+messages-send", "--chat-id", "oc_x", "--text", "hi"]), QuietViolation);
      assert.throws(() => assertLarkAllowed(["mail", "user_mailbox.messages", "send"]), QuietViolation);
      assertLarkAllowed(["im", "+chat-messages-list", "--chat-id", "oc_x"]);
    });
    assert.ok(!isQuiet() && !importActive());
    assert.deepEqual(heard, [], "no admin notice from inside an import");
    // outside the context, the import's label alone is refused
    assert.throws(() => outboxEnqueue(db, { channel: "fake", target: {}, payload: "x", run_id: `${IMPORT_RUN}abc` }), QuietViolation);
    assert.throws(() => db.tx(() => pushEnqueue(db, { cat: "notice", ref: "x:2", text: "x", lane: IMPORT_SRC })), QuietViolation);
    assert.throws(() => submitApproval(db, { kind: "send", requester: IMPORT_SRC } as any), QuietViolation);
    assert.throws(() => ingest(db, { lane: "x", kind: "system", source: IMPORT_SRC, source_msg_id: "q2", payload: {} }), QuietViolation);
    assertLarkAllowed(["im", "+messages-send"]);   // the live hub (outside) is not limited by this
    assert.equal(Number(db.one<{ n: number }>("SELECT COUNT(*) n FROM outbox")!.n), 0);
    assert.equal(Number(db.one<{ n: number }>("SELECT COUNT(*) n FROM push_queue")!.n), 0);
    assert.equal(Number(db.one<{ n: number }>("SELECT COUNT(*) n FROM approvals")!.n), 0);
    assert.equal(Number(db.one<{ n: number }>("SELECT COUNT(*) n FROM inbox")!.n), 0);
    await notify.admin("平时的管理通知");
    assert.equal(heard.length, 1, "outside, notices go out as usual");

    // the channel-send choke point: a row carrying the label (written around enqueue) is failed, not sent
    db.run("INSERT INTO outbox(run_id, channel, target_json, payload, idem_key, ts) VALUES(?, 'fake', '{}', '不该发', 'k-imp-1', ?)", `${IMPORT_RUN}x`, Date.now());
    await new Outbox(db).drain();
    assert.equal(db.one<{ s: string }>("SELECT status s FROM outbox WHERE idem_key='k-imp-1'")!.s, "failed");
    assert.equal(fake.sent.length, 0);

    // what the importer holds instead of lark-cli and the bot client: reads only, inside or outside the context
    const ran: string[][] = [];
    const lark = readOnlyLark(async (args) => { ran.push(args); return "{}"; });
    await lark(["im", "+chat-list", "--as", "user"]);
    await lark(["mail", "user_mailbox.messages", "batch_get", "--data", "{}"]);
    await assert.rejects(lark(["im", "+messages-send", "--chat-id", "oc_x"]), QuietViolation);
    await assert.rejects(lark(["im", "+chat-messages-list", "--download-resources"]), QuietViolation);
    await assert.rejects(lark(["mail", "user_mailbox.messages", "list", "--data", "{}"]), QuietViolation);
    await assert.rejects(lark(["im", "+chat-list"], "stdin"), QuietViolation);
    assert.equal(ran.length, 2);
    const calls: string[] = [];
    const bot = readOnlyBot(async (m, p) => { calls.push(`${m} ${p}`); return {}; });
    await bot("GET", "/open-apis/im/v1/messages", undefined, { container_id: "oc_x" });
    await assert.rejects(bot("POST", "/open-apis/im/v1/messages", { content: "x" }), QuietViolation);
    await assert.rejects(bot("GET", "/open-apis/im/v1/messages", { body: 1 }), QuietViolation);
    await assert.rejects(bot("GET", "/open-apis/contact/v3/users"), QuietViolation);
    assert.deepEqual(calls, ["GET /open-apis/im/v1/messages"]);
  } finally { unregisterChannel("fake"); db.close(); }
});

test("old db: a WAL copy is refused (reading it would write -wal/-shm); a VACUUM INTO copy is read without a trace", () => {
  const wal = oldFixture({ wal: true });
  assert.throws(() => new OldDb(wal.oldDb), /WAL/);
  const o = oldFixture();
  const before = sha(o.oldDb), mtime = statSync(o.oldDb).mtimeMs;
  const old = new OldDb(o.oldDb);
  assert.deepEqual(old.counts(), { messages: 11, life_notes: 2, followups: 1, imports_applied: 1, events: 2, matters: 2, open_asks: 1 });
  assert.equal(old.ownerDm(), BOTDM);
  assert.deepEqual(old.openAsks().map((a) => a.msg_ids), [["om_imp_g5"]]);
  // a --days window: only what's from then on, so a short rehearsal is compared with the same stretch of the old db
  assert.deepEqual(old.conversations(T0 + 2 * DAY).map((c) => [c.chat_id, c.n]), [[BOTDM, 2], [GROUP, 1]]);
  assert.deepEqual(old.openAsks(T0 + DAY + 1), []);
  old.close();
  assert.equal(sha(o.oldDb), before);
  assert.equal(statSync(o.oldDb).mtimeMs, mtime);
  assert.deepEqual(sidecars(o.oldDb), []);
});

// ───────── the whole import ─────────

test("plan → run → verify: history with asks, replies and approval cards; nothing goes out; re-running changes nothing", async () => {
  const r = await rig("imp-e2e");
  try {
    const oldSha = sha(r.old.oldDb), oldMtime = statSync(r.old.oldDb).mtimeMs;
    const inboxBefore = Number(r.hub.db.one<{ n: number }>("SELECT COUNT(*) n FROM inbox")!.n);

    // plan: counts only. No page of messages is read, and no body is in the answer
    const pr = await api(r.h, "POST", "/plan", body(r));
    assert.equal(pr.status, 200, JSON.stringify(pr.body));
    const p = pr.body as Plan;
    assert.ok(![...r.user.calls, ...r.bot.calls].some((c) => c.startsWith("page")), "plan reads no message");
    assert.doesNotMatch(JSON.stringify(p), /合同|报价|周会|评审|周报/);
    const byChat = Object.fromEntries(p.convs.map((c) => [c.chat_id, c]));
    assert.deepEqual([byChat[GROUP]!.n, byChat[P2P]!.n, byChat[QUIET]!.n, byChat[ADMIN]!.n, byChat[BOTDM]!.n], [6, 2, 1, 1, 2]);
    assert.deepEqual([byChat[GROUP]!.via, byChat[ADMIN]!.via, byChat[BOTDM]!.via], ["user", "bot", "bot"]);
    assert.deepEqual([byChat[ADMIN]!.surface, byChat[BOTDM]!.surface, byChat[P2P]!.surface], ["feishu:console", "feishu:dm", "feishu:p2p"]);
    assert.equal(p.messages, 15);
    assert.deepEqual(p.mail.map((m) => m.n), [2, 1]);
    assert.deepEqual(p.imports, [{ old_id: 1, raw: "json", found: true }]);
    // 9 group/DM messages + 3 mails sorted at the default 0.0018 a message
    assert.equal(p.cost.triage, 0.02);
    assert.equal(p.cost.total, 0.02);
    assert.deepEqual(p.errors, []);
    const out: string[] = [];
    process.env.SBOT_HOME = r.h.root;
    assert.equal(await cli(["import", "plan", "--old-db", r.old.oldDb, "--old-home", r.old.oldHome], (s) => out.push(s), (s) => out.push(s)), 0);
    assert.match(out.join("\n"), /15/);

    const s = await planAndRun(r);
    assert.equal(s.state, "done", s.error);
    assert.deepEqual(s.progress.carried, { life_notes: 2, followups: 1, task_seq: 17 });
    assert.equal(s.progress.read, 12);
    assert.equal(s.progress.mail, 3);
    assert.equal(s.progress.sorted, 7);
    assert.equal(s.progress.rules_only, 0);
    assert.equal(s.progress.reapplied, 1);
    assert.deepEqual(s.progress.read_errors, []);

    const db = r.hub.db;
    const q = (sql: string) => db.all<Record<string, unknown>>(sql);
    // nothing said to anyone
    assert.equal(r.fake.sent.length, 0, "no send on any channel");
    const snap = snapshot(q);
    assert.equal(snap.outbox, 0);
    assert.equal(snap.push_queue, 0);
    assert.equal(snap.approvals, 0);
    assert.equal(snap.inbox, inboxBefore);
    // messages with their original ts; the deleted one is not there; the bot's card is skipped; the muted group is digest
    assert.equal(Number(db.one<{ ts: number }>("SELECT ts FROM messages WHERE id='om_imp_g1'")!.ts), T0);
    assert.equal(db.one("SELECT 1 FROM messages WHERE id='om_imp_g6'"), undefined);
    assert.equal(db.one<{ s: string }>("SELECT triage_status s FROM messages WHERE id='om_imp_g4'")!.s, "skipped");
    assert.equal(db.one<{ s: string }>("SELECT triage_status s FROM messages WHERE id='om_imp_q1'")!.s, "digest");
    assert.equal(Number(db.one<{ n: number }>("SELECT COUNT(*) n FROM messages WHERE triage_status IN ('import','pending')")!.n), 0);
    // the ask I answered is closed, the one still waiting on me is open; both were drafts, neither became a card
    assert.equal(db.one<{ s: string }>("SELECT state s FROM events WHERE ref='om_imp_g2'")!.s, "done");
    assert.equal(db.one<{ s: string }>("SELECT state s FROM events WHERE ref='om_imp_g5'")!.s, "open");
    assert.equal(db.one<{ a: string }>("SELECT attn a FROM messages WHERE id='om_imp_g2'")!.a, "answered");
    assert.equal(db.one<{ a: string }>("SELECT attn a FROM messages WHERE id='om_imp_g5'")!.a, "import");
    // carried over
    assert.deepEqual(snap.life_notes.map((n) => n.people_json), ['["甲","乙"]', null]);
    assert.deepEqual(snap.life_notes.map((n) => n.matter_id), [null, null]);
    assert.deepEqual(snap.followups.map((f) => [f.created_by, f.run_id, f.status]), [["agent", "run_m1abc_f00d", "pending"]]);
    assert.equal(JSON.parse(String(snap.followups[0]!.turn_json)).chat, BOTDM);
    assert.deepEqual(snap.task_seq, [{ v: "17" }]);
    assert.deepEqual(snap.id_floors.map((x) => [x.name, Number(x.seq) >= (x.name === "approvals" ? 40 : 120)]), [["approvals", true], ["outbox", true]]);
    // the old import again, its original in raw/
    assert.deepEqual(snap.imports, [{ origin: "示例：旧助手", status: "applied" }]);
    assert.ok(existsSync(join(r.h.raw, "sha256", sha(join(r.old.oldHome, "imports", "1.txt")).slice(0, 2), sha(join(r.old.oldHome, "imports", "1.txt")))), "original under raw/");
    // the model went through the proxy as system@import, on the bulk tier, which without tiers.bulk is light's model
    assert.ok(r.llm.seen.length >= 3);
    assert.ok(r.llm.seen.every((x) => x.body.model === "claude-fake-light"));
    const usage = q("SELECT requester_id, run_id, tier FROM usage");
    assert.ok(usage.length >= 3 && usage.every((u) => u.requester_id === IMPORT_SRC && String(u.run_id).startsWith(IMPORT_RUN) && u.tier === "bulk"), JSON.stringify(usage));

    // verify: numbers only
    const vr = await api(r.h, "POST", "/verify", body(r));
    assert.equal(vr.status, 200);
    const v = vr.body as Verify;
    assert.deepEqual(v.totals, { old: 10, now: 10, fewer: 0 });
    assert.deepEqual(v.conversations.map((c) => [c.chat_id, c.old, c.now]), [[BOTDM, 2, 2], [GROUP, 6, 6], [P2P, 2, 2]]);
    assert.equal(v.raw.old_files, 1);
    assert.equal(v.raw.missing, 0);
    assert.deepEqual(v.carried, { life_notes: [2, 2], followups: [1, 1] });
    assert.deepEqual(v.imports, { old_applied: 1, reapplied: 1 });
    assert.deepEqual(v.old_open_asks, { total: 1, found_open: 1, found_closed: 0, missing: [] });
    assert.deepEqual(v.exits, { outbox: 0, push_queue: 0, outbox_since_run: 0, push_since_run: 0 });
    assert.ok(v.cost.actual > 0 && v.cost.estimate === 0.02);
    assert.deepEqual(v.run, { state: "done", rules_only: 0, read_errors: 0 });
    assert.doesNotMatch(JSON.stringify(v), /合同|报价|周会|评审|周报|五公里/);
    out.length = 0;
    // 09: actual spend more than 30% off the estimate (either way) means the formula needs fixing; the fake prices are far off
    assert.equal(await cli(["import", "verify", "--old-db", r.old.oldDb, "--old-home", r.old.oldHome], (x) => out.push(x), (x) => out.push(x)), 1, out.join("\n"));
    assert.deepEqual(out.join("\n").split("\n").filter((l) => l.startsWith("✗")).map((l) => l.split(/\s+/)[1]), ["花费"]);

    // again: same data, nothing more asked of the model than the (empty) sorting
    const calls = r.llm.seen.length;
    const again = await planAndRun(r);
    assert.equal(again.state, "done", again.error);
    assert.equal(r.llm.seen.length, calls, "nothing to sort the second time");
    assert.deepEqual(snapshot(q), snap);
    assert.equal(r.fake.sent.length, 0);

    // the old db copy and originals: untouched
    assert.equal(sha(r.old.oldDb), oldSha);
    assert.equal(statSync(r.old.oldDb).mtimeMs, oldMtime);
    assert.deepEqual(sidecars(r.old.oldDb), []);
    assert.equal(readFileSync(join(r.old.oldHome, "imports", "1.txt"), "utf8"), r.old.importText);
    cleanSnap = snap;
    cleanCore = snapshot(q, false);

    // the same data read as a --days run from T0 + 2 days: the old side is counted over the same window
    const st = JSON.parse(db.kvGet("import.run")!) as RunState;
    db.kvSet("import.run", JSON.stringify({ ...st, days: 1, from: T0 + 2 * DAY }));
    const w = (await api(r.h, "POST", "/verify", body(r))).body as Verify;
    assert.deepEqual(w.window, { days: 1, from: T0 + 2 * DAY });
    assert.deepEqual(w.conversations.map((c) => [c.chat_id, c.old]), [[BOTDM, 2], [GROUP, 1]]);
    assert.equal(w.totals.fewer, 0);
    assert.equal(w.old_open_asks.total, 0, "the open ask is older than the window");
    db.kvSet("import.run", JSON.stringify(st));
  } finally { await r.close(); }
});

test("resume: a chat that failed to read is filled in by the next run, and my reply in it closes the ask sorted before", async () => {
  const r = await rig("imp-resume");
  try {
    r.user.failOnce = { chat: GROUP, page: 1 };   // the second page (my reply, the bot's card) breaks the first time
    const first = await planAndRun(r);
    assert.equal(first.state, "done", first.error);
    assert.equal(first.progress.read_errors!.length, 1);
    const db = r.hub.db;
    assert.equal(db.one<{ s: string }>("SELECT state s FROM events WHERE ref='om_imp_g2'")!.s, "open", "my reply wasn't read yet");
    const vr = await api(r.h, "POST", "/verify", body(r));
    assert.equal((vr.body as Verify).run.read_errors, 1);
    assert.equal((vr.body as Verify).totals.fewer, 1);

    const second = await planAndRun(r);
    assert.equal(second.state, "done", second.error);
    assert.deepEqual(second.progress.read_errors, []);
    assert.equal(db.one<{ s: string }>("SELECT state s FROM events WHERE ref='om_imp_g2'")!.s, "done", "closed by my reply, read late");
    assert.ok(cleanCore, "needs the clean run before it");
    // what sorting decided can differ (the ask was sorted in a smaller batch); the data is the same
    assert.deepEqual(snapshot((sql) => db.all<Record<string, unknown>>(sql), false), cleanCore);
    assert.equal(r.fake.sent.length, 0);
  } finally { await r.close(); }
});

// ───────── kill -9 in the middle ─────────

const CHILD = join(dirname(fileURLToPath(import.meta.url)), "import-child.ts");
function start(h: Home): Promise<ChildProcess> {
  const env: Record<string, string | undefined> = { ...process.env, SBOT_HOME: h.root, SBOT_SECRETS: h.secrets };
  const c = spawn(process.execPath, [CHILD], { env, stdio: ["ignore", "pipe", "inherit"] });
  return new Promise((ok, bad) => {
    c.stdout!.on("data", (b: Buffer) => { if (b.toString().includes("up")) ok(c); });
    c.on("exit", (code) => bad(new Error(`child exited ${code}`)));
  });
}
const kill9 = (c: ChildProcess) => new Promise<void>((ok) => { c.once("exit", () => ok()); c.kill("SIGKILL"); });
const stop = (c: ChildProcess) => new Promise<void>((ok) => { if (c.exitCode !== null) return ok(); c.once("exit", () => ok()); c.kill("SIGTERM"); });
function q(h: Home, sql: string): Record<string, unknown>[] {
  const db = new DatabaseSync(h.db, { readOnly: true });
  try { return db.prepare(sql).all() as Record<string, unknown>[]; } finally { db.close(); }
}
const stateOf = (h: Home): RunState | null => JSON.parse(String(q(h, "SELECT v FROM kv WHERE k='import.run'")[0]?.v ?? "null"));

test("kill -9 while sorting: the next start resumes the run and ends with the same data as a clean run", async () => {
  let hang = true;
  const llm = await fakeLlm((b) => (hang ? { hang: true } : { text: sortingAnswer(userOf(b)) }));
  const h = await w1dHome("imp-kill", { port: llm.port, files: CONF });
  const old = oldFixture();
  const b = { old_db: old.oldDb, old_home: old.oldHome };
  let c = await start(h);
  try {
    assert.equal((await api(h, "POST", "/plan", b)).status, 200);
    assert.equal((await api(h, "POST", "/run", b)).status, 200);
    await until(() => llm.seen.length >= 1, 30_000, "the first sorting call hanging");
    assert.equal(stateOf(h)?.state, "running");
    assert.equal(stateOf(h)?.step, "triage");
    await kill9(c);
    hang = false;
    c = await start(h);
    const st = await api(h, "GET", "/status");
    assert.equal((st.body as { running: boolean }).running, false, "a killed run doesn't come back by itself");
    assert.equal((await api(h, "POST", "/run", b)).status, 200);
    await until(() => stateOf(h)?.state === "done" || stateOf(h)?.state === "failed", 30_000, "the resumed run");
    assert.equal(stateOf(h)?.state, "done", stateOf(h)?.error);
    assert.ok(cleanSnap, "needs the clean run before it");
    assert.deepEqual(snapshot((sql) => q(h, sql)), cleanSnap);
    assert.deepEqual(sidecars(old.oldDb), []);
  } finally { await stop(c).catch(() => {}); await llm.close(); }
});

// ───────── cost cap and the request checks ─────────

test("cost cap: over import.max_usd run refuses unless --accept-cost covers the estimate; no plan or another window: refused", async () => {
  // 10 dollars a message: 12 sorted messages → 120 over the default cap of 30
  const r = await rig("imp-cost", { models: (port) => fakeModelsYaml(port, "import:\n  per_message_usd: 10\n") });
  try {
    const noPlan = await api(r.h, "POST", "/run", body(r));
    assert.equal(noPlan.status, 409);
    assert.match((noPlan.body as { error: string }).error, /先跑 sbot import plan/);
    const p = await api(r.h, "POST", "/plan", body(r));
    assert.equal((p.body as Plan).cost.total, 120);
    const refused = await api(r.h, "POST", "/run", body(r));
    assert.equal(refused.status, 402);
    assert.match((refused.body as { error: string }).error, /超过 import\.max_usd（30）.*--accept-cost 120/);
    assert.equal((await api(r.h, "POST", "/run", body(r, { accept_cost: 119.99 }))).status, 402);
    const other = await api(r.h, "POST", "/run", body(r, { days: 30, accept_cost: 1000 }));
    assert.equal(other.status, 409, "the plan was for all of history, not 30 days");
    assert.equal(stateOfDb(r), null, "nothing started");
    // the CLI says the same and exits 1
    const err: string[] = [];
    process.env.SBOT_HOME = r.h.root;
    assert.equal(await cli(["import", "run", "--old-db", r.old.oldDb, "--old-home", r.old.oldHome], () => {}, (s) => err.push(s)), 1);
    assert.match(err.join("\n"), /--accept-cost 120/);
    // the request checks: absolute paths, never this hub's own db or home, a sane window
    for (const [b, re] of [
      [{ old_db: "rel/old.db" }, /绝对路径/], [{ old_db: r.h.db }, /自己的库/], [{ old_db: r.old.oldDb, old_home: r.h.root }, /自己的 home/],
      [{ old_db: r.old.oldDb, days: 0 }, /1～3650/], [{ old_db: "/nonexistent/old.db" }, /不在/],
    ] as [Record<string, unknown>, RegExp][]) {
      const x = await api(r.h, "POST", "/plan", b);
      assert.equal(x.status, 400, JSON.stringify(b));
      assert.match((x.body as { error: string }).error, re);
    }
    // the cap covered: it runs
    const ok = await api(r.h, "POST", "/run", body(r, { accept_cost: 120 }));
    assert.equal(ok.status, 200, JSON.stringify(ok.body));
    const s = await currentRun();
    assert.equal(s!.state, "done", s!.error);
    assert.equal(r.fake.sent.length, 0);
  } finally { await r.close(); }
});
test("tiers.bulk: sorting history goes to its model, plan prices a message from its price; live triage stays on light", async () => {
  const bulk = "  bulk: { endpoint: fake, model: qwen-fake-bulk, price: { in: 0.2, out: 0.8 } }\n";
  const r = await rig("imp-bulk", { models: (port) => fakeModelsYaml(port, bulk) });
  try {
    const p = await api(r.h, "POST", "/plan", body(r));
    const each = +((TOKENS_PER_MESSAGE.input * 0.2 + TOKENS_PER_MESSAGE.output * 0.8) / 1e6).toFixed(8);
    assert.ok(each > 0, "a priced bulk tier never makes the estimate (and with it the cap) zero");
    assert.equal((p.body as Plan).cost.per_message, each);
    const s = await planAndRun(r);
    assert.equal(s.state, "done", s.error);
    assert.ok(r.llm.seen.length >= 3);
    assert.ok(r.llm.seen.every((x) => x.body.model === "qwen-fake-bulk"), JSON.stringify(r.llm.seen.map((x) => x.body.model)));
    const usage = r.hub.db.all<{ tier: string; model: string }>("SELECT tier, model FROM usage");
    assert.ok(usage.length > 0, "expected bulk usage records");
    assert.ok(usage.every((u) => u.tier === "bulk" && u.model === "qwen-fake-bulk"), JSON.stringify(usage));
    // a token for light can't ask for bulk (nor the other way round past light, as for every tier)
    const n = r.llm.seen.length;
    const live = proxyCall(r.hub.db, `http://127.0.0.1:${(r.hub.proxy.address() as { port: number }).port}/llm`, 30_000, "triage:");
    await live({ tier: "light", system: "s", user: "u", maxTokens: 10, json: true, requester: "triage" }).catch(() => {});
    assert.equal(r.llm.seen[n]?.body.model, "claude-fake-light", "live triage's light call is untouched");
    assert.equal(r.fake.sent.length, 0);
  } finally { await r.close(); }
});
test("upstream down: sorting falls back to rules; neither the sentinel nor the proxy's alert lines say a word, they are held", async () => {
  // W6b run A: the gateway answered 502 to nearly every call; the sentinel's proxy.errors alert went to push_queue and outbox
  const down = { status: 502, body: JSON.stringify({ type: "error", error: { type: "api_error", message: "upstream down" } }) };
  const r = await rig("imp-down", { respond: () => down, models: (port) => fakeModelsYaml(port, "budgets:\n  run_output_tokens: 1\n") });
  try {
    const s = await planAndRun(r);
    assert.equal(s.state, "done", s.error);
    assert.ok(s.progress.rules_only! > 0 && s.progress.rules_only === s.progress.sorted, JSON.stringify(s.progress));
    const sentinel = new Sentinel({ alert: sentinelAlert(r.hub.db) });
    await sentinel.tick();   // after the run: the import's own failures aren't the live error rate
    assert.equal(JSON.parse(r.hub.db.kvGet("sentinel.findings")!).some((f: { key: string }) => f.key === "proxy.errors"), false);
    // during a run: anything the sentinel finds is held, not pushed
    const n0 = heldNotices().n;
    for (let i = 0; i < 6; i++) r.hub.db.run("INSERT INTO usage(ts, source, tier, requester_id, status) VALUES (?, 'proxy', 'light', 'triage', 502)", Date.now());
    await runQuiet(() => sentinel.tick());
    assert.equal(heldNotices().n, n0 + 1);
    assert.match(heldNotices().items.at(-1)!.text, /最近 30 分钟模型调用 6 次，失败 6 次/);
    assert.equal(r.hub.db.one<{ n: number }>("SELECT COUNT(*) n FROM outbox")!.n, 0);
    assert.equal(r.hub.db.one<{ n: number }>("SELECT COUNT(*) n FROM push_queue")!.n, 0);
    assert.equal(r.fake.sent.length, 0);
  } finally { await r.close(); }
});
const stateOfDb = (r: Rig): RunState | null => JSON.parse(r.hub.db.kvGet("import.run") ?? "null");

// ───────── config --pick ─────────

test("config --pick: feishu.yaml becomes channels.yaml, a file can be edited before it's taken, worker.yaml is only printed", async () => {
  const r = await rig("imp-pick");
  try {
    process.env.SBOT_HOME = r.h.root;
    const answers = ["t", "e"];   // feishu.yaml → take; gate.yaml → edit, then take
    const io: ImportIo = { ask: async () => answers.shift() ?? "s", edit: async (t) => t.replace("proactive_daily_cap: 5", "proactive_daily_cap: 4") };
    const out: string[] = [];
    assert.equal(await cli(["import", "config", "--pick", "--old-home", r.old.oldHome], (s) => out.push(s), (s) => out.push(s), io), 0, out.join("\n"));
    const text = out.join("\n");
    assert.match(text, /feishu\.yaml → channels\.yaml/);
    assert.match(text, /\+\s+workbench_chat: oc_impwork00001/);
    assert.match(text, /工作台换了/, "the widening is shown");
    assert.match(text, /legacy\.yaml（新主不认这个文件，不带）/);
    assert.match(text, /agents: \{\}/, "the node.yaml snippet is printed");
    assert.match(text, /带了 2 个文件/);
    const channels = readFileSync(join(r.h.config, "channels.yaml"), "utf8");
    assert.match(channels, /workbench_chat: oc_impwork00001/);
    assert.match(channels, /mode: shadow/);
    assert.match(channels, /main: \[ ?client, fake ?\]/, "the outlets already there are kept");
    assert.match(readFileSync(join(r.h.config, "gate.yaml"), "utf8"), /proactive_daily_cap: 4/);
    assert.ok(!existsSync(join(r.h.config, "node.yaml")) && !existsSync(join(r.h.config, "legacy.yaml")));
    // the old home is only read
    assert.match(readFileSync(join(r.old.oldHome, "config", "gate.yaml"), "utf8"), /proactive_daily_cap: 5/);

    // nothing said to anyone (W6b: a rehearsal home's --pick sent 10 notices before): the change and widening notices
    // are held where `import status` shows them, and config_changes still has both files
    await new Promise((res) => setTimeout(res, 200));
    const db = r.hub.db, n = (sql: string) => Number(db.one<{ n: number }>(sql)!.n);
    assert.equal(n("SELECT COUNT(*) n FROM outbox"), 0);
    assert.equal(n("SELECT COUNT(*) n FROM push_queue"), 0);
    assert.equal(r.fake.sent.length, 0);
    assert.match(text, /管理通知压下了 3 条/);
    assert.deepEqual(db.all<{ file: string }>("SELECT file FROM config_changes ORDER BY id").map((x) => x.file), ["channels.yaml", "gate.yaml"]);
    const held = JSON.parse(db.kvGet("import.held")!) as { n: number; items: { text: string }[] };
    assert.equal(held.n, 3);
    assert.deepEqual(held.items.map((x) => x.text.split("\n")[0]), ["⚙️ **手动改了 channels.yaml**", "⚠️ **放宽了限制**（手动，channels.yaml）", "⚙️ **手动改了 gate.yaml**"]);
    out.length = 0;
    assert.equal(await cli(["import", "status"], (s) => out.push(s), (s) => out.push(s)), 0);
    assert.match(out.join("\n"), /管理通知压下了 3 条[^]*放宽了限制[^]*工作台换了/);

    // outside the import the same save still tells the admin outlet: only --pick is quiet
    const { saveConfigText, readConfigFile } = await import("../src/config/write.ts");
    const g = readConfigFile("gate.yaml");
    await saveConfigText(db, "gate.yaml", g.text.replace("proactive_daily_cap: 4", "proactive_daily_cap: 3"), g.hash, { source: "manual" });
    await until(() => n("SELECT COUNT(*) n FROM outbox") > 0, 5_000, "a live save notifies");
    assert.equal(JSON.parse(db.kvGet("import.held")!).n, 3);
  } finally { await r.close(); }
});

// ───────── the delta at the cutover (11 「先导后补」) ─────────

test("delta: a second plan + run after a finished one adds only what came since; follow-ups the old core fired are cancelled", async () => {
  const r = await rig("imp-delta");
  const added = [
    { id: "om_imp_g8", chat: GROUP, from: OTHER, kind: "other" as const, at: T0 + 4 * DAY, text: "@小测 周五能交吗", mentions: [OWNER] },
    { id: "om_imp_d3", chat: BOTDM, from: OWNER, kind: "owner" as const, at: T0 + 4 * DAY, text: "记一下：下周一开会" },
  ];
  try {
    const first = await planAndRun(r);
    assert.equal(first.state, "done", first.error);
    assert.equal(first.delta, undefined);
    const db = r.hub.db;
    const oldTimer = db.one<{ id: number }>("SELECT id FROM timers WHERE kind='followup' AND status='pending'")!.id;

    // while the old core keeps running: new messages, a new mail, a life note, its follow-up fired, a new follow-up
    HISTORY.push(...added);
    r.mail.box.INBOX!.unshift({ message_id: "mail_imp_4", internal_date: String(T0 + 4 * DAY), subject: "新的一封", head_from: { mail_address: `jia@${"example.com"}`, name: "甲" }, to: [], thread_id: "th_imp_4", body_plain_text: Buffer.from("看下附件", "utf8").toString("base64url") });
    const old = new DatabaseSync(r.old.oldDb);
    old.prepare("INSERT INTO life_notes(ts, text, domain, people, src) VALUES(?, '游了一千米', 'body', '', 'owner@feishu')").run(T0 + 4 * DAY);
    old.exec("UPDATE timers SET status='done' WHERE kind='followup' AND status='pending'");
    old.prepare("INSERT INTO timers(kind, lane, turn_json, due_at, note, status, created_by, ts) VALUES('followup', NULL, '{}', ?, '提醒交周报', 'pending', 'owner', ?)").run(Date.now() + 7 * DAY, T0 + 4 * DAY);
    old.close();

    // plan counts a pulled chat from its cursor: g7 again (the cursor is inclusive) and g8
    const pr = await api(r.h, "POST", "/plan", body(r));
    assert.equal((pr.body as Plan).convs.find((c) => c.chat_id === GROUP)!.n, 2);
    const calls = r.mail.calls.length, sorted = r.llm.seen.length;
    const s = await planAndRun(r);
    assert.equal(s.state, "done", s.error);
    assert.equal(s.delta, true);
    assert.equal(Number(db.kvGet("observer.cursor")), s.until, "the observer goes on from where the import stopped");
    assert.deepEqual(s.progress.carried, { life_notes: 3, followups: 2, task_seq: 17, cancelled: 1 });
    assert.equal(s.progress.mail, 1);
    // plan counts every mail id (4 pages); the run stops at the first page it already had: INBOX 0 (new), 1 (known), SENT 0
    assert.deepEqual(r.mail.calls.slice(calls).filter((c) => c.startsWith("ids")),
      ["ids INBOX ", "ids INBOX 1", "ids INBOX 2", "ids SENT ", "ids INBOX ", "ids INBOX 1", "ids SENT "]);
    assert.ok(r.llm.seen.length > sorted, "the new ones were sorted");
    assert.equal(Number(db.one<{ n: number }>("SELECT COUNT(*) n FROM messages WHERE triage_status IN ('import','pending')")!.n), 0);
    assert.ok(db.one("SELECT 1 FROM messages WHERE id='om_imp_g8'") && db.one("SELECT 1 FROM messages WHERE id='om_imp_d3'"));
    assert.equal(db.one<{ s: string }>("SELECT state s FROM events WHERE ref='om_imp_g8'")!.s, "open");
    // my DM with the bot: its live cursor is the last DM read, so going live catches up from there (plugin.ts catchUp)
    assert.equal(Number(db.one<{ t: number }>("SELECT last_msg_ts t FROM chat_cursors WHERE chat_id=? AND surface='feishu:dm'", BOTDM)!.t), T0 + 4 * DAY);
    assert.equal(db.one<{ s: string }>("SELECT status s FROM timers WHERE id=?", oldTimer)!.s, "cancelled", "fired by the old core, not again here");
    assert.deepEqual(db.all<{ note: string }>("SELECT note FROM timers WHERE kind='followup' AND status='pending'").map((x) => x.note), ["提醒交周报"]);
    assert.equal(Number(db.one<{ n: number }>("SELECT COUNT(*) n FROM life_notes")!.n), 3);
    // still nothing said to anyone
    assert.equal(r.fake.sent.length, 0);
    assert.equal(Number(db.one<{ n: number }>("SELECT COUNT(*) n FROM outbox")!.n), 0);
    assert.equal(Number(db.one<{ n: number }>("SELECT COUNT(*) n FROM push_queue")!.n), 0);
    const v = (await api(r.h, "POST", "/verify", body(r))).body as Verify;
    assert.deepEqual(v.carried, { life_notes: [3, 3], followups: [1, 1] });
    assert.equal(v.totals.fewer, 0);

    // a third run with nothing new: nothing changes
    const again = await planAndRun(r);
    assert.equal(again.state, "done", again.error);
    assert.deepEqual(again.progress.carried, { life_notes: 3, followups: 2, task_seq: 17, cancelled: 1 });
    assert.equal(Number(db.one<{ n: number }>("SELECT COUNT(*) n FROM life_notes")!.n), 3);
  } finally {
    for (const a of added) HISTORY.splice(HISTORY.findIndex((m) => m.id === a.id), 1);
    await r.close();
  }
});
