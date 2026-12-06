// #107 单事全貌: matter ↔ KB entity bindings and one timeline per matter / project, over a fake KB node.
// Fictional data only.
import { test } from "node:test";
import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import type { Req } from "../../protocol/frames.ts";
import { MatterKbRes, MatterTimelineRes, KbEntityTimelineRes } from "../../protocol/api/ledgers.ts";
import type { KbCapability, KbQueryReq } from "../../protocol/node/kb.ts";
import { ambientHome } from "./helpers.ts";
import { createApi, type DispatchCaller } from "../src/api/index.ts";
import { matchScore, mergeLine } from "../src/api/matter-timeline.ts";
import type { Db } from "../src/db/db.ts";
import type { KbNodeTransport } from "../src/tools/registry.ts";

const PHONE = "d".repeat(64);
const CLIENT: DispatchCaller = { device_id: PHONE, role: "client" };
const NODE: DispatchCaller = { device_id: "e".repeat(64), role: "node" };
let n = 0;
const req = (method: Req["method"], path: string, body?: unknown, query?: Record<string, string>): Req => ({
  t: "req", id: ++n, method, path,
  ...(body !== undefined ? { body } : {}), ...(query ? { query } : {}),
  ...(method !== "GET" ? { client_op_id: `op_${randomBytes(8).toString("hex")}` } : {}),
});

const CAP: KbCapability = { version: "t", ready: true, artifacts: 1, entities: 2, claims: 2, events: 2, lastIngestAt: "", tools: [] };
const DAY = 86_400_000;
const T0 = Date.parse("2026-11-20T00:00:00Z");

/** A KB node answering from fixed rows per entity; `mode` switches it offline or to a pre-#107 text-only node. */
function fakeKb(): KbNodeTransport & { mode: "ok" | "offline" | "old"; calls: KbQueryReq[] } {
  const rows: Record<string, Record<string, Record<string, unknown>[]>> = {
    kb_timeline: {
      "ent:repo:alpha": [
        { id: 1, kind: "git_commit", ts: new Date(T0 + 1 * DAY).toISOString(), agent: "git", summary: "feat: 登录页", artifact_id: null, entity_name: "alpha-app", decision_cues: 0 },
        { id: 2, kind: "decision", ts: new Date(T0 + 2 * DAY).toISOString(), agent: "human", summary: "定了用 SQLite", artifact_id: "a:adr1", artifact_title: "ADR 1", entity_name: "alpha-app", decision_cues: 1 },
      ],
    },
    kb_recent: {
      "ent:repo:alpha": [
        { id: "a:alpha:readme", kind: "markdown", category: "repo_doc", title: "Alpha README", summary: "说明", uri: "/Users/fake/alpha/README.md", mtime: T0 + 3 * DAY, entity_name: "alpha-app" },
        { id: "a:alpha:pr7", kind: "online", category: "online_source", title: "PR #7", summary: "", uri: "https://example.invalid/pr/7", mtime: T0 + 4 * DAY },
      ],
    },
    kb_claims: {
      "ent:repo:alpha": [
        { id: 11, status: "active", topic: "存储", text: "用 SQLite", doc_date: "2026-11-22", superseded_by: null, entity_id: "ent:repo:alpha", source_artifact: "a:adr1" },
        { id: 12, status: "rejected", topic: "存储", text: "用 Postgres", doc_date: "2026-11-10", superseded_by: null, entity_id: "ent:repo:alpha" },
      ],
    },
  };
  const entities = [
    { id: "ent:repo:alpha", kind: "repo", domain: "work:main", name: "alpha-app", aliases: ["阿尔法"] },
    { id: "ent:repo:beta", kind: "repo", domain: "work:main", name: "beta-svc", aliases: [] },
  ];
  const t = {
    mode: "ok" as "ok" | "offline" | "old",
    calls: [] as KbQueryReq[],
    kbNode: () => (t.mode === "offline" ? undefined : { deviceId: "local", kb: CAP }),
    request: async (_device: string, _m: "POST", path: string, body: unknown) => {
      assert.equal(path, "/node/v1/kb/query");
      const q = body as KbQueryReq;
      t.calls.push(q);
      const base = { ok: true, text: q.tool === "kb_read_chunk" ? `# 预览 ${String(q.args?.artifact_id)}` : "…", hitCount: 0, returnedTokens: 0, fullDocsTokens: 0, scope: q.scope, latencyMs: 1 };
      if (t.mode === "old") return { status: 200, body: base };
      const ent = String(q.args?.entity_id ?? "");
      const out = q.tool === "kb_overview" ? entities : rows[q.tool]?.[ent] ?? [];
      return { status: 200, body: { ...base, rows: out } };
    },
  };
  return t;
}

async function setup(tag: string) {
  const { h, db } = await ambientHome(tag);
  db.run("INSERT INTO devices(id, role, name, public_key, created_at) VALUES (?, 'client', 'phone', ?, ?)", PHONE, Buffer.alloc(32, 4), Date.now());
  const kb = fakeKb();
  const api = createApi({ db, blobs: h.blobs, hubSha: () => "testsha", pump: { beatMs: 0 }, kbNodes: kb });
  const call = async (m: Req["method"], p: string, b?: unknown, q?: Record<string, string>, who = CLIENT) =>
    (await api.dispatch(req(m, p, b, q), who)) as { status: number; body: any };
  return { db, kb, call };
}

/** a 主线 with one 子事, and something of every local kind on them */
function seedMatters(db: Db) {
  const m = (title: string, parent: number | null, keys: string[] = []) =>
    Number(db.run("INSERT INTO matters(title, domain, lane, status, keys_json, parent_id, opened_at) VALUES (?, 'work', 'console:main', 'active', ?, ?, ?)",
      title, JSON.stringify(keys), parent, T0).lastInsertRowid);
  const main = m("推进 alpha-app 上线", null, ["阿尔法"]);
  const child = m("登录页验收", main);
  const ev = (mid: number, ts: number, summary: string, level: string, state: string, ref: string) =>
    db.run("INSERT INTO events(ts, source, ref, kind, level, summary, matter_id, state, actor) VALUES (?, 'feishu', ?, 'ask', ?, ?, ?, ?, '虚构同事')", ts, ref, level, summary, mid, state);
  ev(main, T0 + 0.5 * DAY, "群里问上线时间", "reply", "open", "om_fake1");
  ev(child, T0 + 1.5 * DAY, "邮件：验收清单", "fyi", "seen", "mail_fake2");
  db.run("INSERT INTO threads(id, lane, kind, domain, title, matter_id, created_at, last_item_at) VALUES ('th_fake1', 'console:t:th_fake1', 'matter', 'work', '上线排期讨论', ?, ?, ?)", main, T0, T0 + 2.5 * DAY);
  db.run("INSERT INTO tasks(id, goal, status, matter_id, ts) VALUES ('t9', '修登录页样式', 'running', ?, ?)", child, T0 + 3.5 * DAY);
  db.run("INSERT INTO approvals(kind, title, status, matter_id, ts) VALUES ('send', '回复验收邮件', 'pending', ?, ?)", child, T0 + 4.5 * DAY);
  db.run("INSERT INTO matter_ops(ts, kind, summary, by, touches_json) VALUES (?, 'attach', '登录页验收归到主线', 'owner@client', ?)", T0 + 0.2 * DAY, JSON.stringify([`m${child}`, `m${main}`]));
  return { main, child };
}

test("suggestion scoring: names and aliases in the title or keys", () => {
  const alpha = { name: "alpha-app", aliases: ["阿尔法"] };
  assert.equal(matchScore(["推进 alpha-app 上线"], alpha), 1);
  assert.equal(matchScore(["随便", "阿尔法"], alpha), 0.6);
  assert.equal(matchScore(["alpha 的发布"], alpha), 0.4);
  assert.equal(matchScore(["周末去爬山"], alpha), 0);
});

test("mergeLine: dedupe, counts before the kinds filter, newest first, pages with before_ts", () => {
  const it = (id: string, ts: number, kind: string) => ({ id, ts, kind, source: "x", title: id, summary: null, ref: null, meta: {} });
  const items = [it("a", 1, "comms"), it("b", 3, "code"), it("c", 2, "chat"), it("b", 9, "code"), it("d", 4, "decision")];
  const p1 = mergeLine(items, { limit: 2 });
  assert.deepEqual(p1.items.map((x) => x.id), ["d", "b"]);
  assert.deepEqual(p1.counts, { comms: 1, chat: 1, code: 1, decision: 1, task: 0 });
  assert.equal(p1.next_before_ts, 3);
  assert.deepEqual(mergeLine(items, { limit: 2, before_ts: 3 }).items.map((x) => x.id), ["c", "a"]);
  const code = mergeLine(items, { kinds: ["code"] });
  assert.deepEqual(code.items.map((x) => x.id), ["b"]);
  assert.equal(code.counts.comms, 1);
  assert.equal(code.next_before_ts, null);
});

test("bind / unbind a KB entity from the matter, with suggestions from the KB node", async () => {
  const { db, call } = await setup("mt-bind");
  const { main, child } = seedMatters(db);

  const kb0 = await call("GET", `/api/v1/matters/${main}/kb`);
  assert.equal(kb0.status, 200);
  const v0 = MatterKbRes.parse(kb0.body);
  assert.equal(v0.kb.connected, true);
  assert.deepEqual(v0.bindings, []);
  assert.equal(v0.candidates[0]!.id, "ent:repo:alpha", "the title names alpha-app: suggested first");
  assert.equal(v0.candidates[0]!.score, 1);
  assert.equal(v0.candidates.find((c) => c.id === "ent:repo:beta")!.score, 0);

  const b = await call("POST", `/api/v1/matters/${main}/kb`, { entity_id: "ent:repo:alpha", entity_name: "alpha-app" });
  assert.equal(b.status, 200);
  assert.deepEqual(b.body.bindings.map((x: { entity_id: string }) => x.entity_id), ["ent:repo:alpha"]);
  assert.equal(b.body.bindings[0].by, "owner@client");
  // binding again is harmless
  assert.equal((await call("POST", `/api/v1/matters/${main}/kb`, { entity_id: "ent:repo:alpha" })).body.bindings.length, 1);
  // bound ones aren't offered again; the 子事 sees its 主线's binding
  assert.ok(!MatterKbRes.parse((await call("GET", `/api/v1/matters/${main}/kb`)).body).candidates.some((c) => c.id === "ent:repo:alpha"));
  const childKb = MatterKbRes.parse((await call("GET", `/api/v1/matters/${child}/kb`)).body);
  assert.deepEqual(childKb.bindings.map((x) => [x.matter_id, x.entity_id]), [[String(main), "ent:repo:alpha"]]);

  assert.equal((await call("POST", `/api/v1/matters/${child}/kb/unbind`, { entity_id: "ent:repo:alpha" })).status, 404, "a 子事 can't unbind its 主线's");
  const u = await call("POST", `/api/v1/matters/${main}/kb/unbind`, { entity_id: "ent:repo:alpha" });
  assert.equal(u.status, 200);
  assert.deepEqual(u.body.bindings, []);
  assert.equal((await call("POST", `/api/v1/matters/${main}/kb/unbind`, { entity_id: "ent:repo:alpha" })).status, 404);

  assert.equal((await call("POST", "/api/v1/matters/99999/kb", { entity_id: "ent:repo:alpha" })).status, 404);
  assert.equal((await call("POST", `/api/v1/matters/${main}/kb`, { entity_name: "x" })).status, 400);
  // a node never reaches these (authz: 403 on all of /api/v1)
  assert.equal((await call("POST", `/api/v1/matters/${main}/kb`, { entity_id: "ent:repo:alpha" }, undefined, NODE)).status, 403);
  assert.equal((await call("GET", `/api/v1/matters/${main}/timeline`, undefined, undefined, NODE)).status, 403);
});

test("one line per matter: comms, chat, code, decision and task strands together; overview; filters", async () => {
  const { db, kb, call } = await setup("mt-line");
  const { main, child } = seedMatters(db);
  await call("POST", `/api/v1/matters/${main}/kb`, { entity_id: "ent:repo:alpha", entity_name: "alpha-app" });

  const r = await call("GET", `/api/v1/matters/${main}/timeline`);
  assert.equal(r.status, 200);
  const v = MatterTimelineRes.parse(r.body);
  assert.equal(v.kb.connected, true);
  assert.equal(v.kb.error, null);
  const ids = v.items.map((x) => x.id);
  for (const id of ["event:1", "event:2", "thread:th_fake1", "task:t9", "approval:1", "matter_op:1", "kb_event:1", "kb_event:2", "kb_doc:a:alpha:readme", "kb_doc:a:alpha:pr7", "claim:11", "claim:12"]) {
    assert.ok(ids.includes(id), id);
  }
  assert.deepEqual(v.counts, { comms: 2, chat: 1, code: 3, decision: 3, task: 3 });
  // newest first
  assert.deepEqual([...v.items].sort((a, b) => b.ts - a.ts || a.id.localeCompare(b.id)).map((x) => x.id), ids);
  // a local path is never sent as a link; an http one is
  assert.equal(v.items.find((x) => x.id === "kb_doc:a:alpha:readme")!.meta.link, null);
  assert.equal(v.items.find((x) => x.id === "kb_doc:a:alpha:pr7")!.meta.link, "https://example.invalid/pr/7");
  assert.equal(v.items.find((x) => x.id === "kb_event:2")!.kind, "decision");
  assert.equal(v.items.find((x) => x.id === "thread:th_fake1")!.ref, "thread:th_fake1");

  // overview: active decision, the rejected route, and what's still waiting
  assert.deepEqual(v.overview.decisions.map((c) => c.text), ["用 SQLite"]);
  assert.deepEqual(v.overview.settled.map((c) => `${c.status}:${c.text}`), ["rejected:用 Postgres"]);
  assert.deepEqual(v.overview.waiting.map((x) => x.id).sort(), ["approval:1", "event:1", "task:t9"]);
  assert.equal(v.overview.status, "active");

  // KB asked at owner scope with rows, per bound entity
  assert.ok(kb.calls.length > 0, "expected KB calls");
  assert.ok(kb.calls.every((c) => c.scope === "owner" && c.args?.rows === true));
  assert.ok(kb.calls.some((c) => c.tool === "kb_timeline" && c.args?.entity_id === "ent:repo:alpha"));

  // kinds filter keeps the chip counts
  const dec = MatterTimelineRes.parse((await call("GET", `/api/v1/matters/${main}/timeline`, undefined, { kinds: "decision" })).body);
  assert.deepEqual(dec.items.map((x) => x.id).sort(), ["claim:11", "claim:12", "kb_event:2"]);
  assert.equal(dec.counts.comms, 2);
  const two = MatterTimelineRes.parse((await call("GET", `/api/v1/matters/${main}/timeline`, undefined, { kinds: "comms,chat" })).body);
  assert.deepEqual(two.items.map((x) => x.kind).sort(), ["chat", "comms", "comms"]);
  assert.equal((await call("GET", `/api/v1/matters/${main}/timeline`, undefined, { kinds: "gossip" })).status, 400);

  // paging
  const p1 = MatterTimelineRes.parse((await call("GET", `/api/v1/matters/${main}/timeline`, undefined, { limit: "4" })).body);
  assert.equal(p1.items.length, 4);
  assert.ok(p1.next_before_ts);
  const p2 = MatterTimelineRes.parse((await call("GET", `/api/v1/matters/${main}/timeline`, undefined, { limit: "200", before_ts: String(p1.next_before_ts) })).body);
  assert.ok(p2.items.length > 0, "expected non-empty second page");
  assert.ok(p2.items.every((x) => x.ts < p1.next_before_ts!));
  assert.equal(p2.next_before_ts, null);

  // the 子事: its own local strands, its 主线's KB binding
  const c = MatterTimelineRes.parse((await call("GET", `/api/v1/matters/${child}/timeline`)).body);
  assert.ok(c.items.some((x) => x.id === "task:t9") && !c.items.some((x) => x.id === "event:1"));
  assert.ok(c.items.some((x) => x.id === "claim:11"));

  assert.equal((await call("GET", "/api/v1/matters/99999/timeline")).status, 404);
});

test("no binding, KB offline or an old KB node: the hub's own strands only, said honestly", async () => {
  const { db, kb, call } = await setup("mt-degrade");
  const { main } = seedMatters(db);

  // not bound: nothing asked of the KB, no empty KB strands
  const plain = MatterTimelineRes.parse((await call("GET", `/api/v1/matters/${main}/timeline`)).body);
  assert.equal(kb.calls.length, 0);
  assert.deepEqual(plain.bindings, []);
  assert.equal(plain.counts.code, 0);
  assert.equal(plain.counts.comms, 2);
  assert.deepEqual(plain.overview.decisions, []);

  await call("POST", `/api/v1/matters/${main}/kb`, { entity_id: "ent:repo:alpha", entity_name: "alpha-app" });
  kb.mode = "offline";
  const off = MatterTimelineRes.parse((await call("GET", `/api/v1/matters/${main}/timeline`)).body);
  assert.equal(off.kb.connected, false);
  assert.equal(off.bindings[0]!.entity_name, "alpha-app", "the name still shows while the node is offline");
  assert.equal(off.counts.code, 0);
  assert.equal(off.counts.task, 3);
  const offKb = MatterKbRes.parse((await call("GET", `/api/v1/matters/${main}/kb`)).body);
  assert.equal(offKb.kb.connected, false);
  assert.deepEqual(offKb.candidates, []);

  kb.mode = "old";
  const old = MatterTimelineRes.parse((await call("GET", `/api/v1/matters/${main}/timeline`)).body);
  assert.equal(old.kb.connected, true);
  assert.match(old.kb.error ?? "", /版本较旧/);
  assert.equal(old.counts.decision, 0);
});

test("from the project's side: an entity's KB strands plus the matters bound to it", async () => {
  const { db, call } = await setup("mt-entity");
  const { main } = seedMatters(db);
  await call("POST", `/api/v1/matters/${main}/kb`, { entity_id: "ent:repo:alpha", entity_name: "alpha-app" });

  const r = await call("GET", "/api/v1/kb/entities/ent:repo:alpha/timeline");
  assert.equal(r.status, 200);
  const v = KbEntityTimelineRes.parse(r.body);
  assert.equal(v.entity_id, "ent:repo:alpha");
  assert.deepEqual(v.matters.map((m) => m.id), [String(main)]);
  assert.ok(v.items.some((x) => x.id === "kb_event:1"));
  assert.ok(v.items.some((x) => x.id === "task:t9"), "the 子事 of the bound matter comes along");
  assert.deepEqual(v.decisions.map((c) => c.text), ["用 SQLite"]);

  const lone = KbEntityTimelineRes.parse((await call("GET", "/api/v1/kb/entities/ent:repo:beta/timeline")).body);
  assert.deepEqual(lone.matters, []);
  assert.equal(lone.counts.comms, 0);
});

test("a KB document on the line opens as a preview through memory/kb-query (kb_read_chunk)", async () => {
  const { kb, call } = await setup("mt-preview");
  const r = await call("GET", "/api/v1/memory/kb-query", undefined, { tool: "kb_read_chunk", artifact_id: "a:alpha:readme" });
  assert.equal(r.status, 200);
  assert.equal(r.body.ok, true);
  assert.equal(r.body.text, "# 预览 a:alpha:readme");
  assert.equal(kb.calls.at(-1)!.args?.artifact_id, "a:alpha:readme");
  assert.equal((await call("GET", "/api/v1/memory/kb-query", undefined, { tool: "kb_read_chunk" })).status, 400);
});
