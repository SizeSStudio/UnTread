// Issue #269: Out-of-the-box Hub lens integration — Bazi registration, built-in fallback,
// instant preview, cities/shichen lookup, First-Impression Mirror + self_items seeding,
// instant chart_data + local_engine baseline + offline_llm priority + built-in guides,
// side-by-side crosschecks, due_revisits in morning, and §读5.1 privacy isolation.
// Fictional personas & birth dates only.
import { test } from "node:test";
import assert from "node:assert/strict";
import { createHash, randomBytes } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { Req, Res } from "../../protocol/frames.ts";
import type { Hello } from "../../protocol/node/hello.ts";
import { PROTOCOL } from "../../protocol/version.ts";
import {
  CitiesRes,
  CrosscheckRes,
  LensPreviewRes,
  LensesRes,
  MirrorFeedbackRes,
  MirrorRes,
  MorningRes,
  PRIVACY,
  ReadingRes,
} from "../../protocol/api/ledgers.ts";
import { ambientHome } from "./helpers.ts";
import { ensureAgentHome, ensureConfigRepo } from "../src/config/seed.ts";
import { loadAll } from "../src/config/load.ts";
import { createApi, type DispatchCaller } from "../src/api/index.ts";
import { visibleTo } from "../src/api/views.ts";
import { authorize } from "../src/link/roles.ts";
import type { NodePeer } from "../src/link/session.ts";
import { NodeRegistry } from "../src/tasks/nodes.ts";
import { TaskEngine } from "../src/tasks/engine.ts";
import { nodeRoutes } from "../src/tasks/node-api.ts";
import { nodeTools } from "../src/tasks/tools.ts";
import { callTool, toolNamed, type ToolCtx } from "../src/tools/registry.ts";
import { registerLedgerTools } from "../src/ledgers/tools.ts";
import { colOf } from "../src/turn.ts";
import { crosscheckIntact } from "../src/ledgers/crosscheck.ts";
import { openMatter } from "../src/ledgers/matters.ts";
import { morningText, morningView } from "../src/ledgers/morning.ts";
import { chartsDir, setLensRunner } from "../src/lens/lens.ts";
import { nodeLensRunner } from "../src/lens/runner.ts";
import { chartFiles } from "../src/lens/chart.ts";

const PHONE = "e".repeat(64);
const CLIENT: DispatchCaller = { device_id: PHONE, role: "client" };
const NODE: DispatchCaller = { device_id: "f".repeat(64), role: "node" };
const PEOPLE = "owner:\n  name: 林小测\n";
const FICTIONAL_BIRTH = {
  calendar: "solar" as const,
  date: "1993-08-18",
  time: "09:30",
  gender: "female" as const,
  place: "杭州市",
};

let seqId = 1;
const opId = () => `op_${randomBytes(8).toString("hex")}`;
const mkReq = (method: Req["method"], path: string, body?: unknown, client_op_id?: string): Req => ({
  t: "req",
  id: seqId++,
  method,
  path,
  ...(body !== undefined ? { body } : {}),
  ...(client_op_id ? { client_op_id } : {}),
});

async function until(fn: () => boolean, ms = 4000) {
  const end = Date.now() + ms;
  while (!fn()) {
    if (Date.now() > end) throw new Error("timed out waiting for condition");
    await new Promise((r) => setTimeout(r, 10));
  }
}

async function setup(tag: string, selfYaml = "") {
  const { h, db } = await ambientHome(tag, { "people.yaml": PEOPLE, "self.yaml": selfYaml });
  await ensureConfigRepo(h.config);
  writeFileSync(join(h.config, "people.yaml"), PEOPLE);
  writeFileSync(join(h.config, "self.yaml"), selfYaml);
  loadAll();
  await ensureAgentHome(db, h.agentHome, undefined, "test");
  mkdirSync(join(h.agentHome, "self"), { recursive: true });
  registerLedgerTools();
  db.run(
    "INSERT INTO devices(id, role, name, public_key, created_at) VALUES (?, 'client', 'phone', ?, ?)",
    PHONE,
    Buffer.alloc(32, 7),
    Date.now(),
  );
  const api = createApi({ db, blobs: h.blobs, hubSha: () => "testsha", authorize, pump: { beatMs: 0 } });
  const call = async (method: Req["method"], path: string, body?: unknown, opts: { op?: string | null; caller?: DispatchCaller } = {}) => {
    const useOp = opts.op === null ? undefined : opts.op ?? (method === "GET" ? undefined : opId());
    return (await api.dispatch(mkReq(method, path, body, useOp), opts.caller ?? CLIENT)) as { status: number; body: any; seq?: number };
  };
  return { h, db, api, call };
}

class FakeLocalNode implements NodePeer {
  readonly id = "local";
  readonly got: { method: string; path: string; body: any }[] = [];
  #api: ReturnType<typeof createApi>;
  #n = 1;
  constructor(api: ReturnType<typeof createApi>) { this.#api = api; }
  async request(method: Req["method"], path: string, body: unknown): Promise<Res> {
    this.got.push({ method, path, body });
    const b = body as any;
    const out = path === "/node/v1/sessions"
      ? { session_ref: `s-${b.task_id}-${b.attempt}`, workdir: b.cwd ?? "/tmp" }
      : method === "DELETE"
        ? { released: true }
        : {};
    return { t: "res", id: 0, status: 200, body: out } as Res;
  }
  caller(): DispatchCaller { return { device_id: this.id, role: "node", peer: this }; }
  post(path: string, body: unknown) {
    return this.#api.dispatch({ t: "req", id: this.#n++, method: "POST", path, body } as Req, this.caller());
  }
  hello(extra: Partial<Hello> = {}) {
    return this.post("/node/v1/hello", {
      version: PROTOCOL.current,
      sha: "nodesha0000",
      os: "linux",
      agents: [{ kind: "agy", version: "1.5.0", offline: true }],
      capabilities: { agy: { steer: false, resume: true, permissions: true, ask: false } },
      quotas: {},
      cwd: "/home/demo",
      app_version: "0.4.0",
      sessions: [],
      ...extra,
    });
  }
  tool(task: string, call: string, name: string, args: unknown) {
    return this.post("/node/v1/tool-calls", { task_id: task, attempt: 1, tool_call_id: call, name, args });
  }
  events(task: string, es: unknown[]) {
    return this.post(`/node/v1/tasks/${task}/events`, {
      attempt: 1,
      from_seq: 0,
      events: es.map((e, i) => ({ seq: i, ts: Date.now(), e })),
    });
  }
  opens() { return this.got.filter((g) => g.method === "POST" && g.path === "/node/v1/sessions"); }
}

test("lenses list registers bazi + builtin metadata and never blocks built-in lenses on missing scripts/node", async () => {
  setLensRunner(undefined);
  const { call } = await setup("oob-lenses");

  const r1 = await call("GET", "/api/v1/lenses");
  assert.equal(r1.status, 200);
  const parsed1 = LensesRes.parse(r1.body);
  assert.deepEqual(parsed1.lenses.map((l) => l.id), ["bazi", "ziwei", "liuyao"]);
  for (const l of parsed1.lenses) {
    assert.equal(l.builtin, true, `${l.id} should be builtin`);
    assert.ok(l.methods_meta && l.methods_meta.length === l.methods.length, `${l.id} methods_meta`);
  }
  const bazi1 = parsed1.lenses.find((l) => l.id === "bazi")!;
  assert.equal(bazi1.name, "八字");
  assert.deepEqual(bazi1.methods, ["natal", "year", "month", "day"]);
  assert.equal(bazi1.unavailable, "填写出生信息后即可排盘");
  assert.equal(parsed1.lenses.find((l) => l.id === "ziwei")!.unavailable, null);
  assert.equal(parsed1.lenses.find((l) => l.id === "liuyao")!.unavailable, null);

  // Save birth info using suffixed city name ("杭州市") via resolveCity + shichen/uncertain support
  const p0 = await call("GET", "/api/v1/self/profile");
  const saved = await call("PUT", "/api/v1/self/profile", {
    values: { birth: { ...FICTIONAL_BIRTH, shichen: "si", birth_time_uncertain: false } },
    hash: p0.body.hash,
  });
  assert.equal(saved.status, 200, JSON.stringify(saved.body));
  assert.equal(saved.body.values.birth.longitude, 120.155, "resolveCity handles 杭州市");
  assert.equal(saved.body.values.birth.shichen, "si");

  const r2 = await call("GET", "/api/v1/lenses");
  const parsed2 = LensesRes.parse(r2.body);
  assert.equal(parsed2.lenses.find((l) => l.id === "bazi")!.unavailable, null);
});

test("instant POST /api/v1/lenses/preview (zero client_op_id) + GET /api/v1/lenses/cities + #41 date-only normalization", async () => {
  setLensRunner(undefined);
  const { db, call } = await setup("oob-preview-cities");

  // 1. Cities & shichen endpoint
  const cRes = await call("GET", "/api/v1/lenses/cities?q=佛山&limit=5");
  assert.equal(cRes.status, 200);
  const cParsed = CitiesRes.parse(cRes.body);
  assert.equal(cParsed.cities[0]?.name, "佛山");
  assert.equal(cParsed.cities[0]?.province, "广东");
  assert.equal(cParsed.shichen.length, 12);

  const aliasRes = await call("GET", "/api/v1/lenses/cities?q=hangzhou");
  assert.equal(aliasRes.status, 200);
  assert.equal(CitiesRes.parse(aliasRes.body).cities[0]?.name, "杭州");

  // 2. Preview Bazi with ad-hoc birth (place auto-resolved, shichen used without explicit time) — no client_op_id!
  const pBazi = await call("POST", "/api/v1/lenses/preview", {
    lens: "bazi",
    method: "natal",
    target_date: "2026-12-06",
    birth: { calendar: "solar", date: "1993-08-18", shichen: "辰时", gender: "female", place: "佛山" },
  }, { op: null });
  assert.equal(pBazi.status, 200, JSON.stringify(pBazi.body));
  const baziParsed = LensPreviewRes.parse(pBazi.body);
  assert.equal(baziParsed.chart_data.kind, "bazi");
  assert.equal(baziParsed.chart_data.pillars.length, 4);
  assert.ok(baziParsed.chart_text.length > 50);
  assert.ok((baziParsed.summary ?? "").length > 10);

  // 3. Preview Ziwei natal with ad-hoc birth
  const pZiwei = await call("POST", "/api/v1/lenses/preview", {
    lens: "ziwei",
    method: "natal",
    birth: { calendar: "solar", date: "1993-08-18", time: "09:30", gender: "female", place: "杭州" },
  }, { op: null });
  assert.equal(pZiwei.status, 200);
  const zwParsed = LensPreviewRes.parse(pZiwei.body);
  assert.equal(zwParsed.chart_data.kind, "ziwei");
  assert.equal(zwParsed.chart_data.palaces.length, 12);

  // 4. Preview Ziwei Zhanbu & Liuyao with date-only YYYY-MM-DD (verifies #41 normalization to 12:00)
  const pZhanbu = await call("POST", "/api/v1/lenses/preview", {
    lens: "ziwei",
    method: "zhanbu",
    target_date: "2026-06-15",
  }, { op: null });
  assert.equal(pZhanbu.status, 200);
  const zbParsed = LensPreviewRes.parse(pZhanbu.body);
  assert.equal(zbParsed.chart_data.kind, "ziwei");
  assert.equal(zbParsed.chart_data.solarDate, "2026-06-15");

  const pLiuyao = await call("POST", "/api/v1/lenses/preview", {
    lens: "liuyao",
    method: "cast",
    cast_method: "coins",
    question: "虚构：下周协作节奏",
    target_date: "2026-06-15",
  }, { op: null });
  assert.equal(pLiuyao.status, 200);
  const lyParsed = LensPreviewRes.parse(pLiuyao.body);
  assert.equal(lyParsed.chart_data.kind, "liuyao");
  assert.equal(lyParsed.chart_data.castTime, "2026-06-15 12:00");
  assert.equal(lyParsed.chart_data.lines.length, 6);

  // Preview writes nothing to readings table
  assert.equal(db.one<{ n: number }>("SELECT COUNT(*) AS n FROM readings")!.n, 0);
});

test("First-Impression Mirror GET /api/v1/lenses/mirror + POST /api/v1/lenses/mirror/feedback seeds self_items & revisits", async () => {
  setLensRunner(undefined);
  const { h, db, call } = await setup("oob-mirror");

  // Before birth info
  const m0 = await call("GET", "/api/v1/lenses/mirror");
  assert.equal(m0.status, 200);
  const p0 = MirrorRes.parse(m0.body);
  assert.equal(p0.birth_ready, false);
  assert.deepEqual(p0.hypotheses, []);
  assert.equal(p0.voice_ready, false);

  // Add VOICE.md + birth info
  writeFileSync(join(h.agentHome, "VOICE.md"), "# 口吻\n简洁克制。\n");
  const prof = await call("GET", "/api/v1/self/profile");
  await call("PUT", "/api/v1/self/profile", { values: { birth: FICTIONAL_BIRTH }, hash: prof.body.hash });

  const m1 = await call("GET", "/api/v1/lenses/mirror");
  assert.equal(m1.status, 200);
  const p1 = MirrorRes.parse(m1.body);
  assert.equal(p1.birth_ready, true);
  assert.equal(p1.voice_ready, true);
  assert.equal(p1.bazi?.kind, "bazi");
  assert.equal(p1.ziwei?.kind, "ziwei");
  assert.equal(p1.hypotheses.length, 3);

  // Create a done reading so we can also link feedback to reading_id
  const ask = await call("POST", "/api/v1/readings", { lens: "bazi", method: "natal", question: "虚构：初识镜子测试" });
  assert.equal(ask.status, 200);
  const readingId = String(ask.body.reading.id);

  // Submit resonant feedback -> seeds self_items (kind=rhythm, side=nourish, status=endorsed, owner_said=1) + reading_revisit
  const h1 = p1.hypotheses[0]!;
  const fb1 = await call("POST", "/api/v1/lenses/mirror/feedback", {
    hypothesis_id: h1.id,
    hypothesis_text: h1.body,
    feeling: "resonant",
    note: "确实偏先定框架再落地",
    reading_id: readingId,
  });
  assert.equal(fb1.status, 200, JSON.stringify(fb1.body));
  const fbParsed1 = MirrorFeedbackRes.parse(fb1.body);
  assert.equal(fbParsed1.ok, true);
  assert.ok(fbParsed1.self_item_id);
  assert.ok(fbParsed1.revisit_id);

  const item = db.one<Record<string, any>>("SELECT * FROM self_items WHERE id = ?", Number(fbParsed1.self_item_id))!;
  assert.equal(item.kind, "rhythm");
  assert.equal(item.side, "nourish");
  assert.equal(item.status, "endorsed");
  assert.equal(Number(item.owner_said), 1);
  assert.equal(item.note, "确实偏先定框架再落地");

  // Re-fetching mirror reflects saved feedback & owner_note
  const m2 = await call("GET", "/api/v1/lenses/mirror");
  const p2 = MirrorRes.parse(m2.body);
  assert.equal(p2.hypotheses[0]?.feedback, "resonant");
  assert.equal(p2.hypotheses[0]?.owner_note, "确实偏先定框架再落地");

  // Updating feedback on same hypothesis updates the existing self_items row cleanly to candidate
  const fb2 = await call("POST", "/api/v1/lenses/mirror/feedback", {
    hypothesis_id: h1.id,
    hypothesis_text: h1.body,
    feeling: "not_quite",
    note: "换个角度看没那么明显",
  });
  assert.equal(fb2.status, 200);
  assert.equal(fb2.body.self_item_id, fbParsed1.self_item_id);
  const itemAfter = db.one<Record<string, any>>("SELECT * FROM self_items WHERE id = ?", Number(fbParsed1.self_item_id))!;
  assert.equal(itemAfter.status, "candidate");
  assert.equal(itemAfter.note, "换个角度看没那么明显");
});

test("POST /api/v1/readings instant local_engine + chart_data + frozen_hash + 渎则不告 + POST /api/v1/crosschecks", async () => {
  setLensRunner(undefined);
  const { db, call } = await setup("oob-readings-cc");
  const prof = await call("GET", "/api/v1/self/profile");
  await call("PUT", "/api/v1/self/profile", { values: { birth: FICTIONAL_BIRTH }, hash: prof.body.hash });

  // 1. Bazi natal reading executes synchronously with local_engine when no offline node connected
  const baziRes = await call("POST", "/api/v1/readings", {
    lens: "bazi",
    method: "natal",
    question: "虚构：今年节奏怎么分配更从容",
    revisit_at: "2026-12-25",
  });
  assert.equal(baziRes.status, 200, JSON.stringify(baziRes.body));
  const parsedBazi = ReadingRes.parse(baziRes.body);
  const r = parsedBazi.reading;
  assert.equal(r.status, "done");
  assert.equal(r.interpretation_mode, "local_engine");
  assert.equal(r.method_label, "四柱本命");
  assert.equal(r.chart_data?.kind, "bazi");
  assert.ok(r.frozen_hash);
  assert.ok(r.claims.length >= 1);
  assert.equal(r.claims[0]?.revisit_at, "2026-12-25");
  // Verify #41 polish: look_for has clean clause boundary (no mid-phrase truncation)
  assert.ok(!r.claims[0]?.look_for?.includes("，」"));

  // Verify frozen_hash integrity matches exact DB columns
  const dbRow = db.one<Record<string, any>>("SELECT * FROM readings WHERE id = ?", Number(r.id))!;
  const expectedHash = createHash("sha256")
    .update([dbRow.reading, dbRow.notice_json, dbRow.claims_json, dbRow.chart_ref ?? ""].join("\u0000"))
    .digest("hex");
  assert.equal(dbRow.frozen_hash, expectedHash);
  assert.equal(dbRow.chart_ref, `self/charts/bazi/${dbRow.profile_version}`);
  const dir = chartsDir("bazi", dbRow.profile_version);
  assert.deepEqual(readdirSync(dir).sort(), ["README.md", "chart.json", "chart.txt"]);
  assert.match(readFileSync(join(dir, "README.md"), "utf8"), /visibility: owner/);

  // 2. Liuyao cast on a matter enforces ONE_PER_MATTER (渎则不告) unless changed_because is supplied
  const matter = openMatter({ title: "虚构合作评估", domain: "work", lane: "console:main" });
  const ly1 = await call("POST", "/api/v1/readings", {
    lens: "liuyao",
    method: "cast",
    cast_method: "coins",
    matter_id: matter.id,
    question: "虚构：这项合作要不要推进",
  });
  assert.equal(ly1.status, 200, JSON.stringify(ly1.body));
  const lyParsed = ReadingRes.parse(ly1.body);
  assert.equal(lyParsed.reading.status, "done");
  assert.equal(lyParsed.reading.chart_data?.kind, "liuyao");
  if (lyParsed.reading.chart_data?.kind === "liuyao") {
    assert.equal(lyParsed.reading.chart_data.castMethod, "coins");
  }

  const dup = await call("POST", "/api/v1/readings", {
    lens: "liuyao",
    method: "cast",
    matter_id: matter.id,
    question: "虚构：再问一次",
  });
  assert.equal(dup.status, 400);
  assert.match(dup.body.error, /渎则不告/);

  const changed = await call("POST", "/api/v1/readings", {
    lens: "liuyao",
    method: "cast",
    matter_id: matter.id,
    question: "虚构：对方修改了合作范围",
    changed_because: "合作范围缩减了一半",
  });
  assert.equal(changed.status, 200);

  // 3. Explicit mode: "llm" queues even without runner, while still persisting instant chart_data
  const queued = await call("POST", "/api/v1/readings", {
    lens: "ziwei",
    method: "zhanbu",
    mode: "llm",
    question: "虚构：等待离线执行器解读",
  });
  assert.equal(queued.status, 200);
  assert.equal(queued.body.reading.status, "queued");
  assert.equal(queued.body.reading.chart_data?.kind, "ziwei");

  // 4. POST /api/v1/crosschecks auto-resolves reading lens_summary & freezes with intact hash
  const ccRes = await call("POST", "/api/v1/crosschecks", {
    question: "虚构：合作推进互参",
    matter_id: String(matter.id),
    reading_id: String(lyParsed.reading.id),
    facts_summary: "当前已拿到对方报价，预算在可控区间，交付周期偏紧。",
  });
  assert.equal(ccRes.status, 200, JSON.stringify(ccRes.body));
  const ccParsed = CrosscheckRes.parse(ccRes.body);
  assert.equal(ccParsed.crosscheck.kind, "matter");
  assert.deepEqual(ccParsed.crosscheck.reading_ids, [Number(lyParsed.reading.id)]);
  assert.ok(ccParsed.crosscheck.agreements);
  assert.ok(ccParsed.crosscheck.blind_spots);
  assert.ok(ccParsed.crosscheck.suggestion);
  assert.ok(crosscheckIntact(db.one("SELECT * FROM crosschecks WHERE id = ?", Number(ccParsed.crosscheck.id))!));
});

test("offline LLM priority: ready local node runs built-in Bazi chart + injects built-in GUIDE.md + sets offline_llm", async () => {
  const birthLine = 'birth: { calendar: solar, date: "1993-08-18", time: "09:30", gender: female, longitude: 120.155, timezone: 8 }\n';
  const { h, db } = await ambientHome("oob-offline-llm", { "people.yaml": PEOPLE, "self.yaml": birthLine });
  await ensureConfigRepo(h.config);
  writeFileSync(join(h.config, "people.yaml"), PEOPLE);
  writeFileSync(join(h.config, "self.yaml"), birthLine);
  loadAll();
  await ensureAgentHome(db, h.agentHome, undefined, "test");
  db.run("INSERT INTO devices(id, role, name, public_key, created_at) VALUES (?, 'client', 'phone', ?, ?)", PHONE, Buffer.alloc(32, 8), Date.now());
  const nodes = new NodeRegistry({ db, hubSha: () => "hubsha1111", tools: nodeTools });
  const engine = new TaskEngine({ db, h, nodes });
  const api = createApi({ db, blobs: h.blobs, hubSha: () => "hubsha1111", authorize, tasks: engine, node: nodeRoutes({ blobs: h.blobs, nodes, engine }) });
  const fake = new FakeLocalNode(api);
  const emptyPlugin = mkdtempSync(join(tmpdir(), "ut-oob-empty-plugin-"));
  const runner = nodeLensRunner({ db, engine, nodes, plugin: emptyPlugin, charts: chartFiles });
  setLensRunner(runner.run, "builtin-test", runner.ready, runner.status);

  try {
    await fake.hello();
    const res = await api.dispatch(
      mkReq("POST", "/api/v1/readings", { lens: "bazi", method: "natal", question: "虚构：离线模型优先测试" }, opId()),
      CLIENT,
    );
    assert.equal(res.status, 200);
    const rid = Number((res.body as any).reading.id);
    assert.equal((res.body as any).reading.status, "queued");
    assert.equal((res.body as any).reading.chart_data?.kind, "bazi");

    await until(() => fake.opens().length === 1);
    const taskId = db.one<{ id: string }>("SELECT t.id FROM tasks t JOIN kv ON kv.k = 'task.profile:' || t.id WHERE kv.v = 'lens' ORDER BY t.ts DESC LIMIT 1")!.id;
    const listText = ((await fake.tool(taskId, "b1", "lens_read", {})).body as any).text as string;
    assert.match(listText, /charts\/chart\.txt/);
    assert.match(listText, /charts\/chart\.json/);
    assert.match(listText, /skills\/bazi-builtin\/GUIDE\.md/);

    const guideText = ((await fake.tool(taskId, "b2", "lens_read", { path: "skills/bazi-builtin/GUIDE.md" })).body as any).text as string;
    assert.match(guideText, /八字（四柱命理）内置方法指引/);

    await fake.tool(taskId, "b3", "submit_reading", {
      reading: "四柱底色清晰，近期以稳步收口主线为宜，遇到节奏波动时先留半天缓冲（虚构离线模型解读）。",
      notice: ["留意主线优先级"],
      claims: [{ claim: "两周内主线会迎来阶段收口", revisit_at: "2026-12-20" }],
    });
    await until(() => db.one<any>("SELECT status FROM readings WHERE id = ?", rid)!.status === "done");
    await fake.events(taskId, [{ k: "turn_end", stop: "done" }]);

    const done = db.one<Record<string, any>>("SELECT * FROM readings WHERE id = ?", rid)!;
    assert.equal(done.interpretation_mode, "offline_llm");
    assert.ok(done.frozen_hash);
    assert.ok(existsSync(join(chartsDir("bazi", done.profile_version), "chart.json")));
  } finally {
    setLensRunner(undefined);
    engine.registerProfile("lens", undefined);
  }
});

test("morningView().due_revisits and morningText() surface due un-revisited claims up to 5 and clear once revisited", async () => {
  setLensRunner(undefined);
  const { h, db, call } = await setup("oob-morning-revisits");
  const targetDay = "2026-12-10";
  const nowMs = Date.parse("2026-12-10T02:00:00Z"); // 10:00 UTC+8

  const insertDone = (lens: string, claims: { claim: string; revisit_at: string; look_for?: string }[]) =>
    Number(
      db.run(
        "INSERT INTO readings(ts, lens, method, profile_version, question, status, reading, claims_json, frozen_hash, requested_by, done_at) VALUES(?,?,?,?,?,'done',?,?,?,'owner',?)",
        nowMs - 86400_000,
        lens,
        "cast",
        "v1",
        "虚构回看测试",
        "虚构解读正文内容足够长用于测试回看。",
        JSON.stringify(claims),
        "hash_demo",
        nowMs - 86400_000,
      ).lastInsertRowid,
    );

  // Reading A: claim 0 overdue, claim 1 due today, claim 2 future (should NOT appear)
  const rA = insertDone("liuyao", [
    { claim: "逾期回看点A0", revisit_at: "2026-12-08", look_for: "核对A0" },
    { claim: "今天到期回看点A1", revisit_at: "2026-12-10", look_for: "核对A1" },
    { claim: "未来回看点A2", revisit_at: "2026-12-20", look_for: "核对A2" },
  ]);
  // Reading B: whole reading already revisited (claim_idx NULL) -> should NOT appear
  const rB = insertDone("ziwei", [{ claim: "已整条回看B0", revisit_at: "2026-12-09" }]);
  db.run("INSERT INTO reading_revisits(reading_id, claim_idx, ts, text, feeling, src) VALUES(?, NULL, ?, '整条已回看', 'resonant', 'owner@client')", rB, nowMs);

  // Reading C: claim 0 already revisited, claim 1 due -> only C1 appears
  const rC = insertDone("bazi", [
    { claim: "已回看C0", revisit_at: "2026-12-07" },
    { claim: "待回看C1", revisit_at: "2026-12-09" },
  ]);
  db.run("INSERT INTO reading_revisits(reading_id, claim_idx, ts, text, feeling, src) VALUES(?, 0, ?, 'C0已看', 'neutral', 'owner@client')", rC, nowMs);

  // Extra readings to test 5-item cap
  insertDone("liuyao", [
    { claim: "额外D0", revisit_at: "2026-12-10" },
    { claim: "额外D1", revisit_at: "2026-12-10" },
    { claim: "额外D2", revisit_at: "2026-12-10" },
    { claim: "额外D3", revisit_at: "2026-12-10" },
  ]);

  const view = MorningRes.parse(morningView(h.blobs, targetDay));
  assert.ok(view.due_revisits);
  assert.equal(view.due_revisits.length, 5, "capped at 5 due revisits");
  const claimsText = view.due_revisits.map((x) => x.claim);
  assert.ok(claimsText.includes("逾期回看点A0"));
  assert.ok(claimsText.includes("待回看C1"));
  assert.ok(!claimsText.includes("未来回看点A2"));
  assert.ok(!claimsText.includes("已整条回看B0"));
  assert.ok(!claimsText.includes("已回看C0"));

  const mText = morningText(nowMs);
  assert.match(mText, /到期可回看的镜头记录/);
  assert.match(mText, /逾期回看点A0/);

  // Revisit claim 0 of Reading A -> A0 disappears from due_revisits
  const rv = await call("POST", `/api/v1/readings/${rA}/revisits`, { claim_idx: 0, text: "确实有呼应", feeling: "resonant" });
  assert.equal(rv.status, 200);
  const viewAfter = MorningRes.parse(morningView(h.blobs, targetDay));
  assert.ok(!viewAfter.due_revisits!.some((x) => x.reading_id === String(rA) && x.claim_idx === 0));
});

test("§读5.1 privacy isolation: node role gets 403 on all lens/mirror/preview/crosscheck/profile routes and non-whole lanes stay guarded", async () => {
  setLensRunner(undefined);
  const { h, db, call } = await setup("oob-privacy");

  assert.equal(PRIVACY.mirror, "owner");
  assert.equal(PRIVACY.lens_preview, "owner");
  assert.equal(visibleTo("node", "reading", {}), false);
  assert.equal(visibleTo("node", "crosscheck", {}), false);
  assert.equal(visibleTo("node", "self_item", {}), false);

  const nodeCalls: Array<[Req["method"], string, unknown?]> = [
    ["POST", "/api/v1/lenses/preview", { lens: "liuyao" }],
    ["GET", "/api/v1/lenses/cities?q=杭州"],
    ["GET", "/api/v1/lenses/mirror"],
    ["POST", "/api/v1/lenses/mirror/feedback", { hypothesis_id: "m1", hypothesis_text: "x", feeling: "resonant" }],
    ["POST", "/api/v1/crosschecks", { question: "q", facts_summary: "f" }],
    ["GET", "/api/v1/self/profile"],
    ["POST", "/api/v1/readings", { lens: "liuyao", question: "虚构" }],
  ];
  for (const [method, path, body] of nodeCalls) {
    const res = await call(method, path, body, { caller: NODE });
    assert.equal(res.status, 403, `node must receive 403 on ${method} ${path}`);
  }

  // Tool layer R1: workbench (summary access) never gets full local baseline reading text, others get refused
  const mkCtx = (src: string, lane: string): ToolCtx => {
    const run_id = `r_priv_${seqId++}`;
    db.run("INSERT INTO runs(id, lane, session_key, role, tier, status, started) VALUES (?, ?, ?, 'main', 'chat', 'running', ?)", run_id, lane, lane, Date.now());
    return { db, h, run_id, lane, src, col: colOf(src), turn: { channel: "client", surface: "client", src }, replies: 0 };
  };
  const lensTool = toolNamed("lens_reading")!;
  const wbOut = await callTool(lensTool, { lens: "liuyao", method: "cast", question: "虚构：工作台起卦隐私检查" }, mkCtx("owner@feishu", "feishu:wb:fake_room"));
  assert.match(wbOut, /只给一两句/);
  const otherOut = await callTool(lensTool, { lens: "liuyao", method: "cast", question: "虚构：他人会话不应访问" }, mkCtx("feishu:ou_other", "feishu:group:other"));
  assert.match(otherOut, /^error:/);
});

test("chartFiles seamlessly falls back to built-in engines when no external scripts exist and reuses precomputed liuyao hexagram", async () => {
  setLensRunner(undefined);
  const { db, call } = await setup("oob-chart-fallback");
  const prof = await call("GET", "/api/v1/self/profile");
  await call("PUT", "/api/v1/self/profile", { values: { birth: FICTIONAL_BIRTH }, hash: prof.body.hash });

  // Create a queued liuyao reading (mode: llm) so chart_data_json is persisted immediately
  const queued = await call("POST", "/api/v1/readings", {
    lens: "liuyao",
    method: "cast",
    cast_method: "coins",
    mode: "llm",
    question: "虚构：内置回退复现同一卦",
  });
  assert.equal(queued.status, 200);
  const row = db.one<Record<string, any>>("SELECT * FROM readings WHERE id = ?", Number(queued.body.reading.id))!;
  const expectedPrimary = queued.body.reading.chart_data.primary.name as string;

  // With empty HOME and no external scripts, chartFiles seamlessly falls back to built-in engine and reproduces the exact hexagram
  const emptyHome = mkdtempSync(join(tmpdir(), "ut-oob-no-scripts-"));
  const lyBuilt = await chartFiles(
    { reading: row, lens: "liuyao", method: "cast", skills: [], prompt: "", files: {}, cast: "coins" },
    { env: { HOME: emptyHome } },
  );
  assert.ok(lyBuilt.files["cast.txt"]?.includes(expectedPrimary), `cast.txt should match persisted hexagram ${expectedPrimary}`);
  assert.ok(lyBuilt.files["cast.json"]);

  // Ziwei zhanbu built-in fallback
  const zwZhanbu = await chartFiles(
    { reading: { id: 99, question: "虚构紫占" }, lens: "ziwei", method: "zhanbu", skills: [], prompt: "", files: {} },
    { env: { HOME: emptyHome } },
  );
  assert.ok(zwZhanbu.files["event/chart.txt"]);
  assert.ok(zwZhanbu.files["event/chart.json"]);

  // Bazi year method via API completes cleanly with method_label "流年运势"
  const yearRes = await call("POST", "/api/v1/readings", {
    lens: "bazi",
    method: "year",
    question: "虚构：这一年的整体节奏",
  });
  assert.equal(yearRes.status, 200, JSON.stringify(yearRes.body));
  const yearParsed = ReadingRes.parse(yearRes.body);
  assert.equal(yearParsed.reading.status, "done");
  assert.equal(yearParsed.reading.method_label, "流年运势");
  assert.equal(yearParsed.reading.horizon, "year");
  assert.match(yearParsed.reading.period ?? "", /^\d{4}$/);
});

