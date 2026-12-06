// W5a, the hub side of 读参觉改: R1 (§读5.1) in the tools and the review prompts, the three body inputs (P6), tidy,
// crosschecks, suggestions and dismissals, self/ pages and the birth-info form, and the /api/v1 routes over them.
// Fictional data only — the birth data below is made up.
import { test } from "node:test";
import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { existsSync, mkdirSync, readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import type { Req } from "../../protocol/frames.ts";
import { ambientHome } from "./helpers.ts";
import { ensureAgentHome, ensureConfigRepo } from "../src/config/seed.ts";
import { loadAll } from "../src/config/load.ts";
import { createApi, type Api, type DispatchCaller } from "../src/api/index.ts";
import { visibleTo } from "../src/api/views.ts";
import type { Db } from "../src/db/db.ts";
import { callTool, toolNamed, type ToolCtx } from "../src/tools/registry.ts";
import { registerLedgerTools } from "../src/ledgers/tools.ts";
import { colOf } from "../src/turn.ts";
import { accessFor } from "../src/memory/self-guard.ts";
import { reviewWeekText } from "../src/ledgers/reflect.ts";
import { recordEvent } from "../src/ledgers/events.ts";
import { submitCrosscheck } from "../src/ledgers/crosscheck.ts";
import { SuggestError, suggest } from "../src/ledgers/suggest.ts";
import type { Home } from "../src/home.ts";

const PHONE = "c".repeat(64);
const CLIENT: DispatchCaller = { device_id: PHONE, role: "client" };
let n = 0;
const opId = () => `op_${randomBytes(8).toString("hex")}`;
const req = (method: Req["method"], path: string, body?: unknown, client_op_id: string | undefined = opId()): Req =>
  ({ t: "req", id: ++n, method, path, ...(body !== undefined ? { body } : {}), ...(method !== "GET" && client_op_id ? { client_op_id } : {}) });

async function setup(tag: string): Promise<{ h: Home; db: Db; api: Api; call: (m: Req["method"], p: string, b?: unknown, op?: string) => Promise<{ status: number; body: any; seq?: number }> }> {
  const { h, db } = await ambientHome(tag);
  await ensureConfigRepo(h.config);
  loadAll();
  await ensureAgentHome(db, h.agentHome, undefined, "test");
  mkdirSync(join(h.agentHome, "self"), { recursive: true });
  registerLedgerTools();
  db.run("INSERT INTO devices(id, role, name, public_key, created_at) VALUES (?, 'client', 'phone', ?, ?)", PHONE, Buffer.alloc(32, 3), Date.now());
  const api = createApi({ db, blobs: h.blobs, hubSha: () => "testsha", pump: { beatMs: 0 } });
  const call = async (m: Req["method"], p: string, b?: unknown, op?: string) => (await api.dispatch(req(m, p, b, op), CLIENT)) as { status: number; body: any; seq?: number };
  return { h, db, api, call };
}

function ctxFor(db: Db, h: Home, src: string, lane: string): ToolCtx {
  const run_id = `r_w5a_${++n}`;
  db.run("INSERT INTO runs(id, lane, session_key, role, tier, status, started) VALUES (?, ?, ?, 'main', 'chat', 'running', ?)", run_id, lane, lane, Date.now());
  return { db, h, run_id, lane, src, col: colOf(src), turn: { channel: "client", surface: "client", src }, replies: 0 };
}
const tool = (name: string) => { const t = toolNamed(name); assert.ok(t, name); return t; };

// ── R1 ──────────────────────────────────────────────────────────────────────────────────────────────────────────

test("R1: a scheduled review run can't read or write self/ whole; console and my DM can; others get nothing", async () => {
  const { h, db } = await setup("w5a-r1");
  writeFileSync(join(h.agentHome, "self", "practice.md"), "# 功课\n\n每天早上静坐十分钟（虚构）。\n第二行。\n第三行。\n");

  const review = ctxFor(db, h, "job@review_week", "console:main");
  assert.equal(accessFor(review.src, review.lane), "summary");
  for (const [name, args] of [["self_page", { action: "read", path: "self/practice.md" }], ["self_profile", { action: "get" }], ["body_note", { summary: "虚构：头疼" }]] as const) {
    const out = await callTool(tool(name), args, review);
    assert.match(out, /^error: /, `${name} refused in a timer run`);
    assert.doesNotMatch(out, /静坐/, `${name} leaks nothing`);
  }
  // typed, but in a shared place (workbench): whole is refused there too
  const wb = ctxFor(db, h, "owner@feishu", "feishu:wb:fake_thread");
  assert.match(await callTool(tool("self_page"), { action: "read", path: "self/practice.md" }, wb), /^error: /);
  // someone else's conversation: refused before anything is read
  const other = ctxFor(db, h, "feishu:ou_fake_other", "feishu:group:fake");
  assert.equal(accessFor(other.src, other.lane), "none");
  assert.match(await callTool(tool("self_page"), { action: "read", path: "self/practice.md" }, other), /^error: /);
  assert.match(await callTool(tool("timeline_query"), {}, other), /^error: /);

  // whole: a turn I typed in the client, and in my DM
  for (const lane of ["console:main", "feishu:dm:owner"]) {
    const me = ctxFor(db, h, "owner@client", lane);
    assert.equal(accessFor(me.src, lane), "whole");
    const out = await callTool(tool("self_page"), { action: "read", path: "self/practice.md" }, me);
    assert.match(out, /静坐十分钟/, lane);
    assert.match(out, /第三行/, `${lane}: the whole page`);
  }
});

test("R1: summary access cuts owner text to a line or two; review prompts carry self/ pages only as a summary", async () => {
  const { h, db } = await setup("w5a-r1-sum");
  const lines = Array.from({ length: 8 }, (_, i) => `心得第${i + 1}条：虚构的内容`).join("\n");
  writeFileSync(join(h.agentHome, "self", "guidance-notes.md"), `# 建议心得\n\n${lines}\n`);
  const text = reviewWeekText()!;
  assert.ok(text, "a week review text");
  assert.match(text, /建议心得/);
  assert.doesNotMatch(text, /心得第5条/, "not the whole page in a timer-started run");
  assert.match(text, /只给一两句/);

  // readings_query in a timer run: guarded the same way
  db.run("INSERT INTO readings(ts, lens, method, profile_version, question, horizon, period, status, reading, requested_by) VALUES (?,?,?,?,?,?,?,?,?,?)",
    Date.now(), "liuyao", "day", "v1", "今天怎么样（虚构）", "day", "2026-11-29", "done", Array.from({ length: 6 }, (_, i) => `看法第${i + 1}句`).join("\n"), "job");
  const out = await callTool(tool("readings_query"), { full: true }, ctxFor(db, h, "job@lens_day", "console:main"));
  assert.doesNotMatch(out, /看法第6句/);
  const whole = await callTool(tool("readings_query"), { full: true }, ctxFor(db, h, "owner@client", "console:main"));
  assert.match(whole, /看法第6句/);
});

test("R1: the stream sends owner and personal entities to client connections only", () => {
  for (const e of ["reading", "crosscheck", "outlook", "review", "self_item", "body", "note"]) {
    assert.equal(visibleTo("client", e, {}), true, e);
    assert.equal(visibleTo("node", e, {}), false, e);
  }
});

// ── body (P6) ───────────────────────────────────────────────────────────────────────────────────────────────────

test("P6: checkup upload → confirm → booked; a sentence; Health Connect days only while switched on", async () => {
  const { h, db, call } = await setup("w5a-body");
  // off by default: the hub refuses days, nothing is stored
  let r = await call("GET", "/api/v1/body");
  assert.equal(r.status, 200);
  assert.equal(r.body.sync.on, false);
  r = await call("POST", "/api/v1/body/sync/days", { days: [{ date: "2026-11-28", metrics: { steps: 4321 } }] });
  assert.equal(r.status, 409);
  assert.equal((await call("GET", "/api/v1/body")).body.entries.length, 0, "nothing read while off");

  // 1. a sentence
  r = await call("POST", "/api/v1/body", { kind: "symptom", summary: "虚构：这两天睡不好" });
  assert.equal(r.status, 200);
  assert.equal(r.body.body.confirmed, true);
  assert.ok(r.seq, "an optimistic write carries seq");

  // 2. a checkup report in two chunks; nothing in self/body/ before I confirm
  const file = Buffer.from("体检报告（虚构）\n血压 120/80\n");
  const half = Math.ceil(file.length / 2), upload_id = `up_${randomBytes(6).toString("hex")}`;
  const chunk = (offset: number, end: number) => ({ upload_id, name: "report.txt", mime: "text/plain", total: file.length, offset, data_b64: file.subarray(offset, end).toString("base64") });
  r = await call("POST", "/api/v1/body/uploads", chunk(0, half));
  assert.equal(r.status, 200);
  assert.equal(r.body.body, null);
  r = await call("POST", "/api/v1/body/uploads", chunk(half, file.length));
  assert.equal(r.status, 200);
  const entry = r.body.body;
  assert.equal(entry.confirmed, false);
  assert.match(entry.raw_ref, /^body:/);
  assert.ok(!existsSync(join(h.agentHome, "self", "body")), "not booked before confirm");
  assert.equal(readdirSync(join(h.root, "private", "body")).filter((f) => !f.startsWith(".")).length, 1, "the original is in the owner-only area");
  r = await call("POST", `/api/v1/body/${entry.id}/confirm`, { summary: "血压正常（虚构）", metrics: { bp_sys: 120 } });
  assert.equal(r.status, 200);
  assert.equal(r.body.body.confirmed, true);
  assert.equal(readdirSync(join(h.agentHome, "self", "body")).length, 1, "booked into self/body/");
  assert.equal((await call("POST", `/api/v1/body/${entry.id}/confirm`, {})).status, 409, "confirmed once");

  // 3. Health Connect: I switch it on, days come in (upsert per date), off again refuses
  assert.equal((await call("PUT", "/api/v1/body/sync", { on: true })).body.sync.on, true);
  r = await call("POST", "/api/v1/body/sync/days", { days: [{ date: "2026-11-28", metrics: { steps: 4321 } }, { date: "2026-11-27", metrics: { steps: 8000 } }] });
  assert.equal(r.status, 200);
  assert.equal(r.body.saved, 2);
  r = await call("POST", "/api/v1/body/sync/days", { days: [{ date: "2026-11-28", metrics: { steps: 5000 } }] });
  assert.equal(r.status, 200);
  const kinds = (await call("GET", "/api/v1/body")).body.entries.map((e: { kind: string; source: string }) => e.source);
  assert.equal(kinds.length, 4, "a sentence, a checkup, two days (the second sync of 11-28 replaced the first)");
  await call("PUT", "/api/v1/body/sync", { on: false });
  assert.equal((await call("POST", "/api/v1/body/sync/days", { days: [{ date: "2026-11-29", metrics: { steps: 1 } }] })).status, 409);

  // the R1 face of it: a timer run can't add a body note
  const t = toolNamed("body_note")!;
  const out = await callTool(t, { summary: "虚构" }, ctxFor(db, h, "job@review_day", "console:main"));
  assert.match(out, /^error: /);
});

// ── tidy, matters ───────────────────────────────────────────────────────────────────────────────────────────────

test("tidy: answer → op; answering again is 409 with the item; undo puts the event back", async () => {
  const { db, call } = await setup("w5a-tidy");
  const ev = Number((db.run("INSERT INTO events(ts, source, ref, kind, level, summary, state) VALUES (?, 'test', 'e1', 'ask', 'reply', '虚构：等回复', 'open')", Date.now() - 20 * 86400_000)).lastInsertRowid);
  const id = Number(db.run("INSERT INTO matter_reviews(fp, kind, prio, why, data_json, created_at) VALUES ('fp1', 'old_ask', 1, '虚构：很久没回', ?, ?)", JSON.stringify({ event: ev }), Date.now()).lastInsertRowid);
  let r = await call("GET", "/api/v1/tidy");
  assert.equal(r.body.items.length, 1);
  assert.ok(r.body.items[0].options.some((o: { a: string }) => o.a === "done"));
  r = await call("POST", `/api/v1/tidy/${id}`, { a: "done" });
  assert.equal(r.status, 200);
  assert.ok(r.body.op, "a matter_op");
  assert.equal(db.one<{ state: string }>("SELECT state FROM events WHERE id = ?", ev)!.state, "done");
  r = await call("POST", `/api/v1/tidy/${id}`, { a: "done" });
  assert.equal(r.status, 409);
  assert.equal(r.body.tidy.id, String(id));
  r = await call("POST", `/api/v1/tidy/${id}/undo`);
  assert.equal(r.status, 200);
  assert.equal(db.one<{ state: string }>("SELECT state FROM events WHERE id = ?", ev)!.state, "open");
  assert.equal((await call("POST", `/api/v1/tidy/${id}/undo`)).status, 409, "undone once");
});

test("matters and events: regroup, undo, patch; a refusal writes nothing", async () => {
  const { db, call } = await setup("w5a-matters");
  const m = (title: string) => Number(db.run("INSERT INTO matters(title, domain, lane, status, opened_at, last_activity_at) VALUES (?, 'work', 'console:main', 'active', ?, ?)", title, Date.now(), Date.now()).lastInsertRowid);
  const a = m("虚构：换供应商"), b = m("虚构：比价");
  let r = await call("POST", `/api/v1/matters/${b}/regroup`, { op: "attach", target: a });
  assert.equal(r.status, 200);
  assert.equal(r.body.matter.parent_id, a);
  r = await call("GET", `/api/v1/matters/${a}`);
  assert.equal(r.body.children.length, 1);
  assert.ok(r.body.ops.length >= 1);
  const op = r.body.ops[0].id;
  assert.equal((await call("POST", `/api/v1/matter-ops/${op}/undo`)).status, 200);
  const again = await call("POST", `/api/v1/matter-ops/${op}/undo`);
  assert.equal(again.status, 409);
  assert.equal(again.body.matter_op.id, op);
  // a refusal: attach to a matter that isn't there
  const before = db.one<{ n: number }>("SELECT COUNT(*) n FROM matter_ops")!.n;
  r = await call("POST", `/api/v1/matters/${b}/regroup`, { op: "attach", target: 99999 });
  assert.ok(r.status >= 400 && r.status < 500, String(r.status));
  assert.equal(db.one<{ n: number }>("SELECT COUNT(*) n FROM matter_ops")!.n, before);

  const ev = recordEvent({ source: "test", ref: "e2", ts: Date.now(), kind: "ask", level: "reply", summary: "虚构：请确认报价", matter_id: a });
  r = await call("PATCH", `/api/v1/events/${ev}`, { state: "done" });
  assert.equal(r.status, 200);
  assert.equal(r.body.event.state, "done");
  assert.equal((await call("GET", `/api/v1/events?matter_id=${a}`)).body.events.length, 1);
  assert.equal((await call("PATCH", "/api/v1/events/99999", { state: "done" })).status, 404);
});

// ── 参: crosschecks; suggestions and dismissals ─────────────────────────────────────────────────────────────────

test("crosscheck: frozen when written; my revisit appends; disputes stay in 对不上 until I revisit", async () => {
  const { db, call } = await setup("w5a-cc");
  const id = submitCrosscheck({ kind: "ad_hoc", question: "虚构：要不要换工作", sources: [{ slot: "facts", refs: ["note:1"] }, { slot: "mine", refs: [] }],
    agreements: "都说现在不急", disputes: [{ a: { ref: "msg:x1", date: "2026-11-01" }, b: { ref: "note:2", date: "2026-11-20" }, note: "说法相反" }] });
  let r = await call("GET", `/api/v1/crosschecks/${id}`);
  assert.equal(r.status, 200);
  const hash = r.body.crosscheck.frozen_hash;
  assert.equal((await call("GET", "/api/v1/disagreements")).body.disputes.length, 1);
  r = await call("POST", `/api/v1/crosschecks/${id}/revisit`, { feeling: "resonant", text: "对，是这样（虚构）" });
  assert.equal(r.status, 200);
  assert.equal(r.body.crosscheck.frozen_hash, hash, "the frozen part doesn't change");
  assert.equal(r.body.crosscheck.status, "revisited");
  assert.equal((await call("GET", "/api/v1/disagreements")).body.disputes.length, 0);
  assert.throws(() => submitCrosscheck({ kind: "ad_hoc", sources: [{ slot: "facts", refs: [] }] }), /./, "needs something to say");
  void db;
});

test("suggestions: daily cap, dismissed ones don't come back, 去做 puts the opener in the main thread", async () => {
  const { db, call } = await setup("w5a-sugg");
  const s1 = suggest({ text: "虚构：给老同学回个电话", opener: "帮我想想怎么开口" });
  assert.throws(() => suggest({ text: "虚构：给老同学回个电话！" }), (e: unknown) => e instanceof SuggestError && e.status === 409, "same one still waiting");
  suggest({ text: "虚构：周末整理书架" });
  suggest({ text: "虚构：约体检" });
  assert.throws(() => suggest({ text: "虚构：第四条" }), (e: unknown) => e instanceof SuggestError && e.status === 429);
  let r = await call("GET", "/api/v1/suggestions");
  assert.equal(r.body.suggestions.length, 3);
  // 不要了 → the same text (said a little differently) is refused next time
  r = await call("POST", "/api/v1/dismissals", { ref: `suggestion:${r.body.suggestions.find((x: { text: string }) => /书架/.test(x.text)).id}`, reason: "不需要" });
  assert.equal(r.status, 200);
  const dis = r.body.dismissal;
  db.run("DELETE FROM suggestions WHERE origin = 'agent'");   // a new day's cap
  assert.throws(() => suggest({ text: "虚构，周末 整理书架" }), (e: unknown) => e instanceof SuggestError && e.status === 409);
  assert.equal((await call("POST", `/api/v1/dismissals/${dis.id}/lift`)).body.dismissal.status, "lifted");
  suggest({ text: "虚构，周末 整理书架" });

  // 去做 (the main thread exists once a client asks for it: ensureMainThread)
  const { ensureMainThread } = await import("../src/api/writes.ts");
  ensureMainThread(db);
  const s2 = suggest({ text: "虚构：问问装修进度", opener: "装修到哪一步了？" });
  r = await call("POST", `/api/v1/suggestions/${s2.id}/act`, {});
  assert.equal(r.status, 200);
  assert.equal(r.body.suggestion.status, "acted");
  assert.ok(r.body.input_id);
  assert.equal((await call("POST", `/api/v1/suggestions/${s2.id}/act`, {})).status, 409);
  void s1;
});

// ── self items, pages, the birth-info form ──────────────────────────────────────────────────────────────────────

test("self items: I name one, edit, mark, delete; a deleted candidate leaves a dismissal", async () => {
  const { db, call } = await setup("w5a-self-items");
  let r = await call("POST", "/api/v1/self/items", { kind: "habit", text: "虚构：熬夜后第二天容易急躁", side: "drain" });
  assert.equal(r.status, 200);
  const id = r.body.item.id;
  assert.equal(r.body.item.status, "endorsed");
  assert.equal(r.body.item.owner_said, true);
  assert.equal((await call("PATCH", `/api/v1/self/items/${id}`, { note: "冬天更明显" })).body.item.note, "冬天更明显");
  assert.equal((await call("POST", `/api/v1/self/items/${id}/mark`, { status: "let_go" })).body.item.status, "let_go");
  const cand = Number(db.run("INSERT INTO self_items(kind, text, status, evidence_json, owner_said, first_seen, last_seen, updated_at) VALUES ('rhythm', '虚构：周一下午最累', 'candidate', '[]', 0, 1, 1, 1)").lastInsertRowid);
  assert.equal((await call("DELETE", `/api/v1/self/items/${cand}`)).status, 200);
  assert.equal(db.one<{ n: number }>("SELECT COUNT(*) n FROM dismissals WHERE kind = 'self_candidate'")!.n, 1);
  assert.equal((await call("DELETE", `/api/v1/self/items/${cand}`)).status, 404);
  assert.equal((await call("GET", "/api/v1/self/items")).body.items.length, 1);
});

test("self pages: hash lock (409 with the page), generated / frozen pages refused, paths stay under self/", async () => {
  const { call } = await setup("w5a-pages");
  let r = await call("GET", "/api/v1/self/page?path=self/practice.md");
  assert.equal(r.status, 200, JSON.stringify(r.body));
  assert.equal(r.body.text, "");
  r = await call("PUT", "/api/v1/self/page", { path: "self/practice.md", text: "# 功课\n\n- 每天静坐（虚构）\n", hash: r.body.hash });
  assert.equal(r.status, 200, JSON.stringify(r.body));
  assert.equal(r.body.changed, true);
  const stale = await call("PUT", "/api/v1/self/page", { path: "self/practice.md", text: "别的", hash: "0000000000000000" });
  assert.equal(stale.status, 409);
  assert.equal(stale.body.hash, r.body.page.hash, "409 carries the hash it is at now");
  assert.match(stale.body.page.text, /每天静坐/);
  for (const p of ["self/habits.md", "self/charts/ziwei/v1/README.md", "self/outlooks/2026-11.md", "self/body/x.md"])
    assert.equal((await call("PUT", "/api/v1/self/page", { path: p, text: "x", hash: "e3b0c44298fc1c14" })).status, 400, p);
  assert.ok((await call("GET", "/api/v1/self/page?path=self/../config/self.yaml")).status >= 400);
  const pages = (await call("GET", "/api/v1/self/pages")).body.pages;
  assert.ok(pages.some((p: { path: string; editable: boolean }) => p.path === "self/practice.md" && p.editable));
});

test("birth-info form: save with a fictional city fills longitude; stale hash is 409; rollback", async () => {
  const { db, call } = await setup("w5a-profile");
  let r = await call("GET", "/api/v1/self/profile");
  assert.equal(r.status, 200, JSON.stringify(r.body));
  const h0 = r.body.hash;
  r = await call("PUT", "/api/v1/self/profile", { values: { birth: { calendar: "solar", date: "1991-03-14", time: "07:20", gender: "female", place: "杭州" } }, hash: h0 });
  assert.equal(r.status, 200, JSON.stringify(r.body));
  assert.equal(r.body.changed, true);
  assert.equal((r.body.values as any).birth.longitude, 120.155, "the city fills the longitude");
  const change = db.one<{ diff: string }>("SELECT diff FROM config_changes WHERE file = 'self.yaml' ORDER BY id DESC LIMIT 1")!;
  assert.doesNotMatch(change.diff, /1991|杭州/, "config_changes says only that it changed");
  const stale = await call("PUT", "/api/v1/self/profile", { values: { birth: { time: "08:00" } }, hash: h0 });
  assert.equal(stale.status, 409);
  assert.equal(stale.body.hash, r.body.hash);
  const sha = r.body.history.at(-1)?.sha ?? r.body.history[0]?.sha;
  if (sha) {
    const back = await call("POST", "/api/v1/self/profile/rollback", { sha: r.body.history[r.body.history.length - 1].sha });
    assert.ok([200, 404].includes(back.status), JSON.stringify(back.body));
  }
  assert.equal((await call("GET", "/api/v1/lenses")).body.lenses.length >= 2, true);
});

// ── the rest of the routes, once each ───────────────────────────────────────────────────────────────────────────

test("routes: reads answer with seq; notes, persons, relations, readings, outlooks, reviews; retries replay", async () => {
  const { db, call, api } = await setup("w5a-routes");
  for (const p of ["/api/v1/morning", "/api/v1/matters", "/api/v1/events", "/api/v1/topics", "/api/v1/tidy", "/api/v1/self/items", "/api/v1/readings",
    "/api/v1/crosschecks", "/api/v1/disagreements", "/api/v1/outlooks", "/api/v1/reviews", "/api/v1/suggestions"]) {
    const r = await call("GET", p);
    assert.equal(r.status, 200, `${p}: ${JSON.stringify(r.body)}`);
    assert.equal(typeof r.body.seq, "number", p);
  }
  for (const p of ["/api/v1/self/pages", "/api/v1/self/charts", "/api/v1/lenses", "/api/v1/dismissals", "/api/v1/imports", "/api/v1/persons", "/api/v1/graph", "/api/v1/body"])
    assert.equal((await call("GET", p)).status, 200, p);
  assert.equal((await call("GET", "/api/v1/timeline?from=2026-11-01&to=2026-11-29")).status, 200);
  assert.equal((await call("GET", "/api/v1/timeline?from=2026-01-01&to=2026-11-29")).status, 400, "93 days at most");

  // a note, retried with the same op id: one row, the same answer
  const op = opId();
  const n1 = await call("POST", "/api/v1/notes", { text: "虚构：今天跑了五公里", domain: "body" }, op);
  const n2 = await call("POST", "/api/v1/notes", { text: "虚构：今天跑了五公里", domain: "body" }, op);
  assert.equal(n1.status, 200);
  assert.deepEqual(n2.body, n1.body);
  assert.equal(db.one<{ n: number }>("SELECT COUNT(*) n FROM life_notes")!.n, 1);
  assert.equal((await call("POST", "/api/v1/notes", { text: "别的" }, op)).status, 409, "same op id, another body");

  // persons and relations
  const p = (name: string) => Number(db.run("INSERT INTO persons(name, status, created_at) VALUES (?, 'active', ?)", name, Date.now()).lastInsertRowid);
  const a = p("虚构甲"), b = p("虚构乙");
  db.run("INSERT INTO person_aliases(kind, alias, person_id, src, ts) VALUES ('name', '虚构甲', ?, 'test', 1), ('feishu', 'ou_fake_a1', ?, 'test', 1), ('feishu', 'ou_fake_a2', ?, 'test', 1)", a, a, a);
  assert.equal((await call("PATCH", `/api/v1/persons/${a}`, { note: "老同事（虚构）" })).body.person.note, "老同事（虚构）");
  let r = await call("POST", "/api/v1/relations", { a, b, rel: "同事" });
  assert.equal(r.status, 200);
  assert.equal(r.body.relation.conf, "EXTRACTED");
  assert.equal((await call("POST", `/api/v1/relations/${r.body.relation.id}`, { action: "drop" })).body.relation.status, "dropped");
  r = await call("POST", `/api/v1/persons/${a}/split`, { name: "虚构丙", aliases: [{ kind: "feishu", alias: "ou_fake_a1" }, { kind: "feishu", alias: "ou_fake_a2" }] });
  assert.equal(r.status, 200, JSON.stringify(r.body));
  assert.equal(r.body.person.name, "虚构丙");
  assert.equal(db.one<{ n: number }>("SELECT COUNT(*) n FROM person_aliases WHERE person_id = ?", Number(r.body.person.id))!.n >= 2, true);
  const bad = await call("POST", `/api/v1/persons/${a}/split`, { name: "虚构丁", aliases: [{ kind: "name", alias: "虚构甲" }, { kind: "feishu", alias: "ou_nope" }] });
  assert.equal(bad.status, 400);
  assert.equal(db.one<{ n: number }>("SELECT COUNT(*) n FROM persons WHERE name = '虚构丁'")!.n, 0, "the savepoint took the half split back");
  assert.equal((await call("GET", `/api/v1/persons/${a}`)).status, 200);
  assert.equal((await call("GET", "/api/v1/persons/99999")).status, 404);
  r = await call("POST", "/api/v1/persons/merge", { from: b, into: a });
  assert.equal(r.status, 200);
  assert.equal(r.body.other.status, "merged");

  // a reading I ask for in explicit llm mode: queued (no lens runner in tests); a revisit before it's done is refused
  r = await call("POST", "/api/v1/readings", { lens: "liuyao", question: "虚构：这次搬家顺不顺", method: "cast", mode: "llm" });
  assert.equal(r.status, 200, JSON.stringify(r.body));
  assert.equal(r.body.reading.status, "queued");
  assert.equal(r.body.reading.chart_data?.kind, "liuyao");
  assert.equal((await call("POST", `/api/v1/readings/${r.body.reading.id}/revisits`, { text: "还看不出来" })).status, 409);
  // default auto mode falls back cleanly to local_engine with chart_data when no offline runner is ready
  const autoR = await call("POST", "/api/v1/readings", { lens: "liuyao", question: "虚构：默认模式立即出初解", method: "cast" });
  assert.equal(autoR.status, 200, JSON.stringify(autoR.body));
  assert.equal(autoR.body.reading.status, "done");
  assert.equal(autoR.body.reading.interpretation_mode, "local_engine");
  assert.equal((await call("POST", "/api/v1/readings", { lens: "nope", question: "虚构" })).status, 400);

  // an outlook and my revisit
  const ol = Number(db.run("INSERT INTO outlooks(horizon, period, text, status, ts) VALUES ('week', '2026-W48', '虚构：这周留意睡眠', 'sent', ?)", Date.now()).lastInsertRowid);
  r = await call("POST", `/api/v1/outlooks/${ol}/revisits`, { text: "确实睡得少（虚构）", feeling: "resonant" });
  assert.equal(r.status, 200, JSON.stringify(r.body));
  assert.equal(r.body.outlook.revisits.length, 1);

  // a review and what goes with it
  const rv = Number(db.run("INSERT INTO reviews(kind, period, facts, owner_words_json, status, ts) VALUES ('week', '2026-W48', '虚构的事实', '[]', 'unchatted', ?)", Date.now()).lastInsertRowid);
  r = await call("GET", `/api/v1/reviews/${rv}`);
  assert.equal(r.status, 200, JSON.stringify(r.body));
  assert.equal(r.body.outlooks.length, 1);

  // the node role never reaches these
  assert.equal((await api.dispatch(req("GET", "/api/v1/self/pages"), { device_id: "d".repeat(64), role: "node" })).status, 403);
  // writes need a client_op_id
  assert.equal((await api.dispatch(req("POST", "/api/v1/notes", { text: "x" }, ""), CLIENT)).status, 400);
});
