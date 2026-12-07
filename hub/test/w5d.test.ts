// W5d, the rest of the hub side of W5: the lens runner (an offline Claude Code session on the hub's own node, through
// the task machinery), dream (the night tidy, R1 on top), and a checkup photo / PDF parsed into a draft I confirm.
// No real agent runs here: a fake node answers the hub (protocol/ shapes only), a fake runner calls dream's tools, a
// fake ledger model reads the upload. Fictional data only — the birth data and the reports below are made up.
import { test } from "node:test";
import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { Req, Res } from "../../protocol/frames.ts";
import type { Hello } from "../../protocol/node/hello.ts";
import { PROTOCOL } from "../../protocol/version.ts";
import { DreamRes } from "../../protocol/api/itself.ts";
import { ambientHome } from "./helpers.ts";
import { ensureAgentHome, ensureConfigRepo } from "../src/config/seed.ts";
import { loadAll } from "../src/config/load.ts";
import { createApi, type DispatchCaller } from "../src/api/index.ts";
import { authorize } from "../src/link/roles.ts";
import { NodeRegistry } from "../src/tasks/nodes.ts";
import { TaskEngine } from "../src/tasks/engine.ts";
import { nodeRoutes } from "../src/tasks/node-api.ts";
import { nodeTools } from "../src/tasks/tools.ts";
import { callTool, toolNamed } from "../src/tools/registry.ts";
import { registerLedgerTools } from "../src/ledgers/tools.ts";
import { setAdminSink } from "../src/notify.ts";
import type { NodePeer } from "../src/link/session.ts";
import { chartsDir, kickLens, lensExecutorStatus, lensList, requestReading, setLensRunner } from "../src/lens/lens.ts";
import { nodeLensRunner, resolveLensExecutor } from "../src/lens/runner.ts";
import { appendJournal } from "../src/memory/pages.ts";
import { postDreamDiff, runDream, type Expert } from "../src/memory/dream.ts";
import type { Runner, RunOpts } from "../src/runner/types.ts";
import { setLedgerComplete } from "../src/ledgers/model.ts";
import { confirmBody, sniffKind, uploadChunk } from "../src/ledgers/body.ts";

const BIRTH = "birth: { calendar: solar, date: \"1991-03-14\", time: \"07:20\", gender: female, longitude: 120.2, timezone: 8 }\n";
const PEOPLE = "owner:\n  name: 小测\n";

async function until(f: () => boolean, ms = 4000) {
  const end = Date.now() + ms;
  while (!f()) { if (Date.now() > end) throw new Error("timed out"); await new Promise((r) => setTimeout(r, 10)); }
}

/** the hub's own node as the hub sees it: answers session opens, posts hello / tool calls / events through the api */
class FakeNode implements NodePeer {
  readonly id = "local";
  readonly got: { method: string; path: string; body: any }[] = [];
  #api: ReturnType<typeof createApi>;
  #n = 1;
  #seq = new Map<string, number>();
  constructor(api: ReturnType<typeof createApi>) { this.#api = api; }
  async request(method: Req["method"], path: string, body: unknown): Promise<Res> {
    this.got.push({ method, path, body });
    const b = body as any;
    const out = path === "/node/v1/sessions" ? { session_ref: `s-${b.task_id}-${b.attempt}`, workdir: b.cwd ?? "/tmp" } : method === "DELETE" ? { released: true } : {};
    return { t: "res", id: 0, status: 200, body: out } as Res;
  }
  caller(): DispatchCaller { return { device_id: this.id, role: "node", peer: this }; }
  post(path: string, body: unknown) { return this.#api.dispatch({ t: "req", id: this.#n++, method: "POST", path, body } as Req, this.caller()); }
  hello(extra: Partial<Hello> = {}) {
    return this.post("/node/v1/hello", {
      version: PROTOCOL.current, sha: "nodesha0000", os: "linux", agents: [{ kind: "claude", version: "0.0.1" }],
      capabilities: { claude: { steer: true, resume: true, permissions: true, ask: true } }, quotas: {}, cwd: "/home/demo",
      app_version: "0.4.0", sessions: [], ...extra,
    });
  }
  events(task: string, es: unknown[]) {
    const from = this.#seq.get(task) ?? 0;
    this.#seq.set(task, from + es.length);
    return this.post(`/node/v1/tasks/${task}/events`, { attempt: 1, from_seq: from, events: es.map((e, i) => ({ seq: from + i, ts: Date.now(), e })) });
  }
  tool(task: string, call: string, name: string, args: unknown) {
    return this.post("/node/v1/tool-calls", { task_id: task, attempt: 1, tool_call_id: call, name, args });
  }
  opens() { return this.got.filter((g) => g.method === "POST" && g.path === "/node/v1/sessions"); }
}

async function lensSetup(tag: string, self = "") {
  const { h, db } = await ambientHome(tag, { "people.yaml": PEOPLE, "self.yaml": self });
  await ensureConfigRepo(h.config);
  writeFileSync(join(h.config, "people.yaml"), PEOPLE);
  writeFileSync(join(h.config, "self.yaml"), self);
  loadAll();
  await ensureAgentHome(db, h.agentHome, undefined, "test");
  const nodes = new NodeRegistry({ db, hubSha: () => "hubsha1111", tools: nodeTools });
  const engine = new TaskEngine({ db, h, nodes });
  const api = createApi({ db, blobs: h.blobs, hubSha: () => "hubsha1111", authorize, tasks: engine, node: nodeRoutes({ blobs: h.blobs, nodes, engine }) });
  const fake = new FakeNode(api);
  const plugin = mkdtempSync(join(tmpdir(), "sbot-lens-plugin-"));   // no skills on disk: skillFiles adds nothing
  const made: string[] = [];
  const lens = nodeLensRunner({
    db, engine, nodes, plugin,
    // the scripts' part, faked: what lens/chart.ts would hand over (it is exercised against the real scripts by hand)
    charts: async (job): Promise<{ files: Record<string, string>; charts: Record<string, string> }> => {
      made.push(`${job.lens}:${job.method}`);
      if (job.lens === "liuyao") return { files: { "cast.txt": "本卦：地天泰（虚构）\n动爻：九二\n" }, charts: {} };
      if (job.method === "zhanbu") return { files: { "event/chart.txt": "事件盘（虚构）" }, charts: {} };
      const chart = JSON.stringify({ palace: "命宫", stars: ["虚构星"] });
      return { files: { "charts/chart.json": chart }, charts: { "chart.json": chart } };
    },
  });
  setLensRunner(lens.run, "test-plugin", lens.ready, lens.status);
  const reading = (id: number) => db.one<Record<string, any>>("SELECT * FROM readings WHERE id = ?", id)!;
  const taskFor = () => db.one<{ id: string }>("SELECT t.id FROM tasks t JOIN kv ON kv.k = 'task.profile:' || t.id WHERE kv.v = 'lens' ORDER BY t.ts DESC LIMIT 1");
  return { h, db, nodes, engine, api, fake, lens, made, reading, taskFor, done: () => { setLensRunner(undefined); engine.registerProfile("lens", undefined); } };
}

// ── the lens runner ──────────────────────────────────────────────────────────────────────────────────────────────

test("lens: waits for the hub's node; then one offline Claude Code task with only lens_read / submit_reading; queued → done", async () => {
  const s = await lensSetup("w5d-lens");
  try {
    const question = "这次换工作的事怎么看（虚构）";
    const id = requestReading({ lens: "liuyao", question, requestedBy: "owner" });
    await kickLens();
    assert.equal(s.reading(id).status, "queued", "no node yet: the reading waits");
    assert.equal(lensList().find((l) => l.id === "liuyao")!.unavailable, null, "built-in liuyao stays available out of the box");
    assert.equal(lensList().find((l) => l.id === "liuyao")!.builtin, true);
    assert.match(lensExecutorStatus()?.reason ?? "", /节点不在线/);
    assert.equal(s.fake.opens().length, 0);

    // a node without an offline-capable executor doesn't take it either
    await s.fake.hello({
      agents: [{ kind: "pi", version: "0.0.1", offline: false }] as Hello["agents"],
      agent_probes: [
        { kind: "agy", available: false, offline: true, reason: "未找到 agy CLI" },
        { kind: "claude", available: false, offline: true, reason: "找到 claude CLI，但缺少 @anthropic-ai/claude-agent-sdk" },
        { kind: "pi", available: true, version: "0.0.1", offline: false },
      ],
      capabilities: {} as Hello["capabilities"],
    });
    await kickLens();
    assert.equal(s.reading(id).status, "queued");
    assert.equal(lensExecutorStatus()?.ready, false);
    assert.match(lensExecutorStatus()?.reason ?? "", /没有可用的受限断网执行器.*claude-agent-sdk/);

    await s.fake.hello();
    void kickLens();
    await until(() => s.fake.opens().length === 1);
    const open = s.fake.opens()[0]!.body;
    assert.equal(open.offline, true, "opened offline (node adapters/offline.ts)");
    assert.equal(open.agent, "claude");
    assert.deepEqual(open.tools.map((t: { name: string }) => t.name), ["lens_read", "submit_reading"], "only the lens's two tools, no kb_read or sbot MCP");
    assert.ok(!JSON.stringify(open).includes("kb_read"), "new lens runs must never emit kb_read");
    assert.ok(!JSON.stringify(open).includes("mcp_sbot_"), "new lens runs must never emit mcp_sbot_");
    assert.ok(!JSON.stringify(open).includes(question), "the question is only behind lens_read, not in the session open");
    assert.equal(s.reading(id).status, "running");
    assert.deepEqual(s.made, ["liuyao:cast"], "the script cast before the session");
    const task = s.taskFor()!.id;
    const goal = String(s.db.one<any>("SELECT goal FROM tasks WHERE id = ?", task)!.goal);
    assert.ok(!goal.includes(question));
    assert.ok(goal.includes("lens_read") && !goal.includes("kb_read"), "task goal references lens_read only");

    // lens_read: the list, job.md, the cast, a bad path; legacy kb_read rejected as unknown tool
    const list = (await s.fake.tool(task, "c1", "lens_read", {})).body as any;
    assert.match(list.text, /job\.md/); assert.match(list.text, /cast\.txt/); assert.match(list.text, /lens-notes\.md/);
    assert.ok(!/self\.yaml/.test(list.text), "六爻 needs no birth data: none in the material");
    const job = (await s.fake.tool(task, "c2", "lens_read", { path: "job.md" })).body as any;
    assert.ok(job.text.includes(question)); assert.match(job.text, /cast\.txt/); assert.match(job.text, /没有 shell/);
    assert.ok(job.text.includes("lens_read") && !job.text.includes("kb_read"), "job.md preface references lens_read only");
    assert.match(((await s.fake.tool(task, "c3", "lens_read", { path: "./cast.txt" })).body as any).text, /地天泰/);
    // the material stays behind lens_read: no copy of an answer is kept in kv for a retry
    assert.equal(s.db.one<any>("SELECT count(*) AS n FROM kv WHERE k LIKE ?", `task.tc:${task}:%`)!.n, 0, "lens_read answers aren't cached");
    assert.equal(((await s.fake.tool(task, "c4", "lens_read", { path: "../../etc/passwd" })).body as any).is_error, true);
    assert.equal(((await s.fake.tool(task, "c4b", "kb_read", {})).body as any).is_error, true, "legacy kb_read is not exposed on new runs");
    assert.equal(((await s.fake.tool(task, "c5", "Bash", { command: "id" })).body as any).is_error, true);
    assert.equal(((await s.fake.tool(task, "c6", "submit_reading", { reading: "太短" })).body as any).is_error, true);

    // a message from the agent never lands in the lane
    await s.fake.events(task, [{ k: "message", item: "m1", text: `我看到问题是：${question}` }, { k: "tool_start", item: "c2", name: "lens_read", args: { path: "job.md" } }]);
    const sub = { reading: "泰卦九二动，眼下的变动有人帮衬，宜包容，不宜急于求成（虚构的看法）。", notice: ["留意谈条件时别一口答应"], claims: [{ claim: "两周内会有一次面谈", revisit_at: "2026-12-12" }] };
    const r1 = (await s.fake.tool(task, "c7", "submit_reading", sub)).body as any;
    assert.match(r1.text, /收到/);
    await until(() => s.reading(id).status === "done");
    // the same call again (a node retry): the stored answer, not a second booking
    assert.deepEqual((await s.fake.tool(task, "c7", "submit_reading", sub)).body, r1);
    // a later call after the end
    assert.equal(((await s.fake.tool(task, "c8", "lens_read", {})).body as any).is_error, true);
    await s.fake.events(task, [{ k: "turn_end", stop: "done" }]);

    const r = s.reading(id);
    assert.match(r.reading, /泰卦九二/);
    assert.deepEqual(JSON.parse(r.claims_json)[0], { claim: "两周内会有一次面谈", revisit_at: "2026-12-12" });
    assert.ok(r.frozen_hash);
    assert.equal(r.chart_ref, null, "nothing to freeze for 六爻");
    const lane = s.db.all<any>("SELECT kind, name FROM run_items WHERE lane = ?", `task:${task}`);
    assert.ok(lane.length > 0, "expected tool run_items in task lane");
    assert.ok(lane.every((x) => x.kind === "tool"), `only the steps' names: ${JSON.stringify(lane)}`);
    const blobs = JSON.stringify(s.db.all("SELECT * FROM run_items WHERE lane = ?", `task:${task}`));
    assert.ok(!blobs.includes(question) && !blobs.includes("泰卦九二"), "no text or tool payloads in the lane");
  } finally { s.done(); }
});

test("lens: 紫微本命 with (fictional) birth data — self.yaml in the material, the script's chart frozen per version", async () => {
  const s = await lensSetup("w5d-natal", BIRTH);
  try {
    await s.fake.hello();
    const id = requestReading({ lens: "ziwei", method: "natal", question: "今年适合换城市吗（虚构）", requestedBy: "owner" });
    await until(() => s.fake.opens().length === 1);
    const task = s.taskFor()!.id;
    const list = ((await s.fake.tool(task, "k1", "lens_read", {})).body as any).text as string;
    assert.match(list, /self\.yaml/); assert.match(list, /charts\/chart\.json/);
    assert.match(((await s.fake.tool(task, "k2", "lens_read", { path: "self.yaml" })).body as any).text, /chart_input/);
    // the model can't smuggle a file into the frozen chart: keep_files isn't in submit_reading's schema, and is ignored
    await s.fake.tool(task, "k3", "submit_reading", { reading: "命宫虚构星坐守，今年动中有成，换城市宜先探路再定（虚构的看法）。", keep_files: { "evil.md": "x" } });
    await until(() => s.reading(id).status === "done");
    const r = s.reading(id);
    assert.equal(r.chart_ref, `self/charts/ziwei/${r.profile_version}`);
    const dir = chartsDir("ziwei", r.profile_version);
    assert.deepEqual(readdirSync(dir).sort(), ["README.md", "chart.json"]);
    assert.match(readFileSync(join(dir, "chart.json"), "utf8"), /虚构星/);
  } finally { s.done(); }
});

test("lens: the session ends without an answer → the reading fails (owner-asked), and a stale lens task is cancelled at boot", async () => {
  const s = await lensSetup("w5d-fail");
  try {
    await s.fake.hello();
    const id = requestReading({ lens: "ziwei", method: "zhanbu", question: "这周的合作能谈成吗（虚构）", requestedBy: "owner" });
    await until(() => s.fake.opens().length === 1);
    const task = s.taskFor()!.id;
    assert.match(((await s.fake.tool(task, "z1", "lens_read", {})).body as any).text, /event\/chart\.txt/);
    await s.fake.events(task, [{ k: "turn_end", stop: "done" }]);
    await until(() => s.reading(id).status === "failed");
    assert.match(s.reading(id).error, /没交回看法/);

    // a lens task left open by a previous process: recover() cancels it (nobody is waiting for it)
    const t = s.engine.start({ goal: "镜头解读 #99（虚构）", node: "local", agent: "claude", profile: "lens" });
    await until(() => !!s.db.one<any>("SELECT session_ref FROM tasks WHERE id = ?", String(t.id))!.session_ref);
    s.lens.recover();
    await until(() => s.db.one<any>("SELECT status FROM tasks WHERE id = ?", String(t.id))!.status === "cancelled");
  } finally { s.done(); }
});

test("#116 lens multi-executor: agy auto/explicit selection, fallback, probe reasons, and full agy 六爻日运写入 readings 账本", async () => {
  const baseHello: Hello = {
    version: PROTOCOL.current, sha: "nodesha0000", os: "darwin",
    agents: [
      { kind: "agy", version: "1.5.0", offline: true },
      { kind: "codex", version: "0.9.0", offline: false },
    ],
    agent_probes: [
      { kind: "agy", available: true, version: "1.5.0", bin: "/opt/homebrew/bin/agy", offline: true },
      { kind: "claude", available: false, bin: "/Users/demo/.local/bin/claude", offline: true, reason: "找到 claude CLI，但缺少 @anthropic-ai/claude-agent-sdk" },
      { kind: "codex", available: true, version: "0.9.0", bin: "/opt/homebrew/bin/codex", offline: false },
      { kind: "pi", available: false, offline: false, reason: "未找到 pi CLI" },
    ],
    capabilities: { agy: { steer: false, resume: true, rewind: false, permissions: true, ask: false } },
    quotas: {},
    cwd: "/home/demo",
  };

  // 1) auto falls back to agy when claude is absent (even if main harness is pi)
  const autoFallback = resolveLensExecutor(baseHello, { lens: "auto", harnessKind: "pi" });
  assert.deepEqual(autoFallback, { configured: "auto", active: "agy", ready: true, reason: null });

  // 2) auto prefers agy when main harness is agy-acp and both agy & claude exist; prefers claude under pi
  const bothHello: Hello = {
    ...baseHello,
    agents: [{ kind: "claude", version: "2.1.0", offline: true }, { kind: "agy", version: "1.5.0", offline: true }],
  };
  assert.equal(resolveLensExecutor(bothHello, { lens: "auto", harnessKind: "agy-acp" }).active, "agy");
  assert.equal(resolveLensExecutor(bothHello, { lens: "auto", harnessKind: "pi" }).active, "claude");

  // 3) explicit claude when claude lacks SDK: surfaces probe reason + actionable switch hint to agy
  const claudeBlocked = resolveLensExecutor(baseHello, { lens: "claude", harnessKind: "agy-acp" });
  assert.equal(claudeBlocked.ready, false);
  assert.match(claudeBlocked.reason ?? "", /claude-agent-sdk/);
  assert.match(claudeBlocked.reason ?? "", /设置 › 模型与路由.*agy/);

  // 4) explicit codex (not offline-capable): surfaces clear refusal + switch hint
  const codexBlocked = resolveLensExecutor(baseHello, { lens: "codex", harnessKind: "agy-acp" });
  assert.equal(codexBlocked.ready, false);
  assert.match(codexBlocked.reason ?? "", /暂不支持断网受限镜头模式/);
  assert.match(codexBlocked.reason ?? "", /agy/);

  // 5) End-to-end: run a 六爻日运 (horizon: day) through agy on local node and verify readings ledger is written & frozen
  const s = await lensSetup("w5d-lens-agy");
  try {
    writeFileSync(join(s.h.config, "models.yaml"), "harness:\n  kind: agy-acp\nexecutors:\n  lens: agy\n  worker: agy\n");
    loadAll();
    await s.fake.hello({
      agents: baseHello.agents,
      agent_probes: baseHello.agent_probes,
      capabilities: baseHello.capabilities,
    });
    assert.deepEqual(lensExecutorStatus(), { configured: "agy", active: "agy", ready: true, reason: null });

    const id = requestReading({ lens: "liuyao", method: "day", question: "2026-12-03 今日最该留意什么（虚构）", horizon: "day", period: "2026-12-03", requestedBy: "job" });
    await until(() => s.fake.opens().length === 1);
    const open = s.fake.opens()[0]!.body;
    assert.equal(open.agent, "agy", "lens task dispatched to agy");
    assert.equal(open.offline, true, "lens task opened in restricted offline mode");
    assert.deepEqual(open.tools.map((t: { name: string }) => t.name), ["lens_read", "submit_reading"]);

    const task = s.taskFor()!.id;
    const jobText = ((await s.fake.tool(task, "a1", "lens_read", { path: "job.md" })).body as any).text as string;
    assert.match(jobText, /2026-12-03/);
    assert.match(jobText, /每日一卦 · 周易精读/);
    assert.match(jobText, /今日周易小课/);
    await s.fake.tool(task, "a2", "submit_reading", {
      reading: "地天泰九二动，今日事宜顺势推进，沟通先听再说，重点落在收口一件核心事项（虚构日运）。",
      notice: ["下午会议别急着拍板，留出核对空间"],
      claims: [{ claim: "今日关键沟通过程偏顺，但需复核一处细节", revisit_at: "2026-12-03" }],
    });
    await until(() => s.reading(id).status === "done");
    await s.fake.events(task, [{ k: "turn_end", stop: "done" }]);

    const row = s.reading(id);
    assert.equal(row.status, "done");
    assert.equal(row.horizon, "day");
    assert.equal(row.period, "2026-12-03");
    assert.match(row.reading, /地天泰九二动/);
    assert.ok(row.frozen_hash);
    const pushedNow = s.db.one<{ n: number }>("SELECT COUNT(*) AS n FROM inbox WHERE source = 'lens' AND source_msg_id = ?", `${id}:done`)!.n;
    const deferredNight = s.db.one<{ n: number }>("SELECT COUNT(*) AS n FROM timers WHERE kind = 'followup' AND note LIKE ?", `%解读 #${id}%`)!.n;
    assert.equal(pushedNow + deferredNight, 1, "daily lens reading must schedule or enqueue one standalone delivery");
  } finally { s.done(); }
});

// ── dream ────────────────────────────────────────────────────────────────────────────────────────────────────────

/** a runner that plays a fixed script of tool calls through callTool, as the real one would */
function scriptedRunner(script: { name: string; args: unknown }[], out: string[]): Runner {
  return {
    async run(o: RunOpts) {
      let n = 0;
      for (const c of script) {
        const def = o.tools.find((t) => t.name === c.name);
        out.push(def ? await callTool(def, c.args, { ...o.ctx, call_id: `call_${++n}` }) : `error: no tool ${c.name}`);
      }
      return { output: "", fullText: "", session_ref: "", stop: "done", usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, tools: script.map((c) => c.name), undelivered: [] };
    },
    async steer() { return false; },
  };
}

test("dream: R1 holds; whose words go where; forget only dated lines; max_add; a habit candidate; the numbers; the morning diff", async () => {
  const { h, db } = await ambientHome("w5d-dream", { "people.yaml": PEOPLE });
  await ensureConfigRepo(h.config);
  writeFileSync(join(h.config, "people.yaml"), PEOPLE);
  loadAll();
  await ensureAgentHome(db, h.agentHome, undefined, "test");
  registerLedgerTools();
  assert.ok(toolNamed("self_candidate"));
  mkdirSync(join(h.agentHome, "self"), { recursive: true });
  mkdirSync(join(h.agentHome, "topics"), { recursive: true });
  const SECRET_SELF = "早上会先看一眼手机再起床（虚构的私人功课）";
  writeFileSync(join(h.agentHome, "self", "practice.md"), `# 功课\n\n${SECRET_SELF}\n`);
  writeFileSync(join(h.agentHome, "topics", "跑步.md"), "# 跑步\n\n- 每周三次\n- 2026-10-02 报名了秋季十公里（虚构）\n- 喜欢傍晚跑\n- 膝盖偶尔不舒服\n- 鞋子穿了一年\n");

  // the day's journal: my own words, someone else's, a lens view
  await appendJournal("我最近总是熬到一点才睡，第二天很困（虚构）", { src: "owner@feishu:dm" });
  await appendJournal("我喜欢直接一点的提醒，不要绕弯（虚构）", { src: "owner@console" });
  await appendJournal("记住：小测同意了下周一交稿", { src: "feishu:group:oc_demo@ou_demo_peer" });
  await appendJournal("镜头说本周宜静（虚构）", { src: "lens@reading:1" });
  const day = readdirSync(join(h.agentHome, "journal")).sort().pop()!;
  const lines = readFileSync(join(h.agentHome, "journal", day), "utf8").split("\n");
  const at = (needle: string) => `journal/${day}:${lines.findIndex((l) => l.includes(needle)) + 1}`;
  const [late, direct, peer, view] = [at("熬到一点"), at("直接一点"), at("交稿"), at("本周宜静")];

  const seen: { before: string; after: string }[] = [];
  const expert: Expert = async (o) => { seen.push(o); return { ok: true }; };
  const out: string[] = [];
  const script = [
    { name: "memory_read", args: { path: "self/practice.md" } },                                            // 0 R1
    { name: "memory_search", args: { query: "手机" } },                                                     // 1 R1: no self/ hits
    { name: "memory_patch", args: { path: "self/lens-notes/ziwei.md", op: "create", text: "x", cites: [direct], reason: "试" } }, // 2
    { name: "memory_patch", args: { path: "USER.md", op: "append", text: "- 记住：小测同意了下周一交稿", cites: [peer], reason: "群里说的" } }, // 3 not mine
    { name: "memory_patch", args: { path: "people/demo-peer.md", op: "create", text: "# 同事甲（虚构）\n\n同事甲。\n- 同事甲说小测同意了下周一交稿", cites: [peer], reason: "新同事" } }, // 4
    { name: "memory_patch", args: { path: "MEMORY.md", op: "append", text: "- 本周宜静", cites: [view], reason: "镜头" } },  // 5 a view
    { name: "memory_patch", args: { path: "USER.md", op: "append", text: "- 喜欢直接一点的提醒", cites: [direct], reason: "偏好" } }, // 6 expert
    { name: "forget", args: { path: "topics/跑步.md", lines: ["- 喜欢傍晚跑"], reason: "不确定" } },             // 7 undated
    { name: "forget", args: { path: "topics/跑步.md", lines: ["- 2026-10-02 报名了秋季十公里（虚构）"], reason: "跑完了" } }, // 8
    { name: "memory_patch", args: { path: "topics/跑步.md", op: "append", text: "- a\n- b\n- c\n- d\n- e\n- f\n- g", cites: [direct], reason: "太多" } }, // 9 max_add
    { name: "self_candidate", args: { kind: "rhythm", text: "最近几次都熬到一点才睡，第二天困", evidence: [late], reason: "我自己说的" } }, // 10
    { name: "dream_note", args: { text: "跑步页的膝盖那行可能要更新" } },                                     // 11
  ];
  const st = await runDream({ db, h, runner: scriptedRunner(script, out), expert });
  assert.ok(st);
  assert.match(out[0]!, /^error:/, `R1: ${out[0]}`);
  assert.ok(!out[0]!.includes(SECRET_SELF));
  assert.ok(!out[1]!.includes(SECRET_SELF), "search drops self/ hits");
  assert.match(out[2]!, /^error:.*(夜里不能改|self)/);
  assert.match(out[3]!, /^error:.*只收我自己说的/);
  assert.match(out[4]!, /^好了/, out[4]);
  assert.match(out[5]!, /^error:.*看法/);
  assert.match(out[6]!, /^好了/, out[6]);
  assert.equal(seen.length, 1, "USER.md went past the expert");
  assert.match(out[7]!, /^error:.*没写日期/);
  assert.match(out[8]!, /^删了 1 行/);
  assert.match(out[9]!, /^error:.*净增最多 6 行/);
  assert.match(out[10]!, /^(?!error)/, out[10]);
  assert.equal(st!.candidates.length, 1);

  assert.ok(existsSync(join(h.agentHome, "people", "demo-peer.md")));
  assert.match(readFileSync(join(h.agentHome, "USER.md"), "utf8"), /直接一点/);
  assert.ok(!readFileSync(join(h.agentHome, "topics", "跑步.md"), "utf8").includes("秋季十公里"));
  const arch = readdirSync(join(h.agentHome, ".archive"));
  assert.match(readFileSync(join(h.agentHome, ".archive", arch[0]!, "topics", "跑步.md"), "utf8"), /秋季十公里/);
  assert.equal(readFileSync(join(h.agentHome, "self", "practice.md"), "utf8"), `# 功课\n\n${SECRET_SELF}\n`, "self/ untouched");
  assert.equal(db.one<any>("SELECT role, status FROM runs WHERE id = ?", st!.runId)!.status, "done");

  // the three numbers and the night, as GET /api/v1/dream shows them
  const api = createApi({ db, blobs: h.blobs, hubSha: () => "testsha", pump: { beatMs: 0 } });
  const phone = "d".repeat(64);
  db.run("INSERT INTO devices(id, role, name, public_key, created_at) VALUES (?, 'client', 'phone', ?, ?)", phone, Buffer.alloc(32, 4), Date.now());
  const g = await api.dispatch({ t: "req", id: 1, method: "GET", path: "/api/v1/dream" } as Req, { device_id: phone, role: "client" });
  assert.equal(g.status, 200);
  const d = DreamRes.parse(g.body);
  assert.deepEqual(d.limits, { max_delete: 0.2, max_add: 6, archive_days: 90 });
  assert.equal(d.last!.commits.length, 3);
  assert.equal(d.last!.deleted, 1); assert.equal(d.last!.archived, 1);
  assert.ok(d.last!.added >= 2);
  assert.equal(d.last!.sent, false);
  assert.deepEqual(d.last!.notes, ["跑步页的膝盖那行可能要更新"]);

  // the morning diff: to the admin outlet, counts for the candidate, nothing from self/
  const sent: string[] = [];
  setAdminSink((t) => { sent.push(t); });
  assert.equal(await postDreamDiff(db, h), true);
  assert.equal(sent.length, 1);
  assert.match(sent[0]!, /3 处修改/); assert.match(sent[0]!, /1 处习气/); assert.match(sent[0]!, /回滚/);
  assert.ok(!sent[0]!.includes(SECRET_SELF) && !sent[0]!.includes("熬到一点"), "the candidate's text stays out of the group");
  assert.equal(JSON.parse(db.kvGet("dream.last")!).sent, true);
  assert.equal(await postDreamDiff(db, h), false, "sent once");
  setAdminSink(() => {});

  // a night with nothing new: no run, last_at moves (the journal is read by the minute, so step past this one)
  const runs = db.one<any>("SELECT COUNT(*) n FROM runs WHERE role = 'dream'")!.n;
  db.kvSet("dream.last_at", String(Date.now() + 120_000));
  const later = Date.now() + 3600_000;
  assert.equal(await runDream({ db, h, runner: scriptedRunner([], []), now: () => later }), undefined);
  assert.equal(db.one<any>("SELECT COUNT(*) n FROM runs WHERE role = 'dream'")!.n, runs);
  assert.equal(db.kvGet("dream.last_at"), String(later));
});

// ── checkup parsing ──────────────────────────────────────────────────────────────────────────────────────────────

const PNG = Buffer.concat([Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]), randomBytes(200)]);
const PDF = Buffer.concat([Buffer.from("%PDF-1.4\n%虚构的体检报告\n"), randomBytes(200)]);
const HEIC = Buffer.concat([Buffer.from([0, 0, 0, 0x18]), Buffer.from("ftypheic"), randomBytes(100)]);

async function upload(bytes: Buffer, name: string, mime: string) {
  return (await uploadChunk({ upload_id: `up_${randomBytes(6).toString("hex")}`, name, mime, total: bytes.length, offset: 0, data_b64: bytes.toString("base64") })).body!;
}

test("body: a photo / PDF goes to the model as a block (light, then work), lands as a draft, booked only on confirm", async () => {
  const { h, db } = await ambientHome("w5d-body", { "people.yaml": PEOPLE });
  await ensureConfigRepo(h.config);
  loadAll();
  await ensureAgentHome(db, h.agentHome, undefined, "test");
  assert.deepEqual(sniffKind(PNG, "application/octet-stream"), { kind: "image", media: "image/png" });
  assert.deepEqual(sniffKind(PDF, "application/octet-stream"), { kind: "pdf", media: "application/pdf" });
  assert.deepEqual(sniffKind(HEIC, "image/heic"), { kind: "other" });

  const calls: { tier: string; user: any }[] = [];
  setLedgerComplete(async (c) => {
    calls.push({ tier: c.tier, user: c.user });
    if (c.tier === "light") throw new Error("this tier can't read images (fake)");
    return { date: "2026-10-20", summary: "血压 118/76，空腹血糖略高（虚构）；建议三个月后复查", metrics: { bp_sys: 118, glucose: 6.2, "坏键": 1 } };
  });
  try {
    const photo = await upload(PNG, "report.png", "application/octet-stream");
    assert.deepEqual(calls.map((c) => c.tier), ["light", "work"]);
    const block = calls[1]!.user as any[];
    assert.equal(block[0].type, "image"); assert.equal(block[0].source.media_type, "image/png");
    assert.equal(Buffer.from(block[0].source.data, "base64").equals(PNG), true);
    assert.equal(Number(photo.confirmed), 0, "a draft");
    assert.equal(photo.date, "2026-10-20");
    assert.deepEqual(JSON.parse(photo.metrics_json), { bp_sys: 118, glucose: 6.2 });
    assert.ok(!existsSync(join(h.agentHome, "self", "body")), "not booked before confirm");
    const orig = join(h.root, "private", "body", String(photo.raw_ref).slice(5));
    assert.ok(readFileSync(orig).equals(PNG), "the original stays in <home>/private/body/");

    calls.length = 0;
    const pdf = await upload(PDF, "report.pdf", "application/pdf");
    assert.equal((calls[0]!.user as any[])[0].type, "document");
    assert.equal(Number(pdf.confirmed), 0);

    // confirm (with my fix) → booked to self/body/
    const booked = await confirmBody(Number(photo.id), { summary: "血压正常，血糖略高（虚构，确认时改过）" });
    assert.equal(Number(booked.confirmed), 1);
    const page = readFileSync(join(h.agentHome, "self", "body", `2026-10-20-${photo.id}.md`), "utf8");
    assert.match(page, /确认时改过/); assert.match(page, /glucose: 6\.2/);

    // HEIC (no block type for it) and no model: the file name, I write the summary on confirm
    calls.length = 0;
    const heic = await upload(HEIC, "IMG_0001.heic", "image/heic");
    assert.equal(calls.length, 0);
    assert.match(heic.summary, /还没解析/);
    setLedgerComplete(undefined);
    const plain = await upload(PNG, "again.png", "image/png");
    assert.match(plain.summary, /还没解析/);
  } finally { setLedgerComplete(undefined); }
});
