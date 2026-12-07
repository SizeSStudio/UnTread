// Issue #186 (PD-04): main-agent task_* orchestration tools, liveTasksSection + secretary prompt,
// permission-column isolation, and idempotent handleTurnEnd auto-report wake-up loop. Fictional data only.
import { test } from "node:test";
import assert from "node:assert/strict";
import type { Req, Res } from "../../protocol/frames.ts";
import type { Hello } from "../../protocol/node/hello.ts";
import { PROTOCOL } from "../../protocol/version.ts";
import { ambientHome } from "./helpers.ts";
import { createApi, type DispatchCaller } from "../src/api/index.ts";
import { authorize } from "../src/link/roles.ts";
import { NodeRegistry } from "../src/tasks/nodes.ts";
import { TaskEngine } from "../src/tasks/engine.ts";
import { notifyOriginLaneOnTaskEnd } from "../src/tasks/engine-finish.ts";
import { nodeRoutes } from "../src/tasks/node-api.ts";
import { nodeTools } from "../src/tasks/tools.ts";
import { registerBuiltinTools } from "../src/tools/builtin.ts";
import { registerTaskTools, setTaskRuntime } from "../src/tools/tasks.ts";
import { callTool, toolNamed, toolsFor, toolsForDraft, type ToolCtx } from "../src/tools/registry.ts";
import { liveTasksSection, systemPrompt } from "../src/runner/prompt.ts";
import { Dispatcher } from "../src/dispatch.ts";
import { colOf, type TurnContext } from "../src/turn.ts";
import { loadAll, useConfigDir } from "../src/config/load.ts";
import { refreshKnown } from "../src/tools/redact.ts";
import { setAdminSink } from "../src/notify.ts";
import type { NodePeer } from "../src/link/session.ts";
import type { RunOpts, RunResult, Runner } from "../src/runner/types.ts";

registerBuiltinTools();
registerTaskTools();

const SECRET = "zz-fictional-task-secret-9876";

type Handler = (body: any, path: string) => { status: number; body?: unknown };

class FakeNode implements NodePeer {
  readonly id: string;
  readonly got: { method: string; path: string; body: any }[] = [];
  on: Record<string, Handler> = {};
  #api: ReturnType<typeof createApi>;
  #n = 1;
  #seq = new Map<string, number>();

  constructor(id: string, api: ReturnType<typeof createApi>) {
    this.id = id;
    this.#api = api;
    this.on = {
      "POST /node/v1/sessions": (b) => ({
        status: 200,
        body: {
          session_ref: b.resume_ref ?? `s-${b.task_id}-${b.attempt}`,
          workdir: b.worktree ? `${b.cwd}/.sbot-wt/${b.task_id}` : b.cwd,
          ...(b.worktree ? { worktree: { path: `${b.cwd}/.sbot-wt/${b.task_id}`, repo: b.worktree.repo, branch: b.worktree.branch } } : {}),
        },
      }),
      "POST turns": () => ({ status: 200, body: {} }),
      "POST steer": () => ({ status: 200, body: { applied: true } }),
      "POST interrupt": () => ({ status: 200, body: {} }),
      "POST permission": () => ({ status: 200, body: { ok: true } }),
      "DELETE session": () => ({ status: 200, body: { released: true } }),
    };
  }

  async request(method: Req["method"], path: string, body: unknown): Promise<Res> {
    this.got.push({ method, path, body });
    const key = this.on[`${method} ${path}`]
      ? `${method} ${path}`
      : /\/turns$/.test(path) ? "POST turns"
      : /\/steer$/.test(path) ? "POST steer"
      : /\/interrupt$/.test(path) ? "POST interrupt"
      : /^\/node\/v1\/permissions\//.test(path) ? "POST permission"
      : method === "DELETE" ? "DELETE session"
      : `${method} ${path}`;
    const h = this.on[key];
    const r = h ? h(body, path) : { status: 404, body: { error: "fake: no route" } };
    return { t: "res", id: 0, status: r.status, ...(r.body === undefined ? {} : { body: r.body }) } as Res;
  }

  caller(): DispatchCaller { return { device_id: this.id, role: "node", peer: this }; }
  post(path: string, body: unknown, method: Req["method"] = "POST") {
    return this.#api.dispatch({ t: "req", id: this.#n++, method, path, body } as Req, this.caller());
  }

  hello(extra: Partial<Hello> = {}) {
    return this.post("/node/v1/hello", {
      version: PROTOCOL.current,
      sha: "nodesha0000",
      os: "darwin",
      agents: [{ kind: "agy", version: "1.0.0" }, { kind: "claude", version: "0.0.1" }],
      capabilities: {
        agy: { steer: true, resume: true, permissions: true, ask: true },
        claude: { steer: true, resume: true, permissions: true, ask: true },
      },
      quotas: {},
      cwd: "/tmp/demo-ws",
      app_version: "0.4.0",
      sessions: [],
      ...extra,
    });
  }

  events(task: string, attempt: number, es: unknown[]) {
    const k = `${task}:${attempt}`;
    const from = this.#seq.get(k) ?? 0;
    this.#seq.set(k, from + es.length);
    return this.post(`/node/v1/tasks/${task}/events`, {
      attempt,
      from_seq: from,
      events: es.map((e, i) => ({ seq: from + i, ts: Date.now(), e })),
    });
  }
}

async function until(f: () => boolean, ms = 4000, label = "condition") {
  const end = Date.now() + ms;
  while (!f()) {
    if (Date.now() > end) throw new Error(`timed out waiting for ${label}`);
    await new Promise((r) => setTimeout(r, 15));
  }
}

let runSeq = 0;

async function setup() {
  const { h, db } = await ambientHome(
    "task-tools",
    { "people.yaml": "owner:\n  name: 小测\n" },
    `DEMO_TASK_SECRET=${SECRET}\n`,
  );
  useConfigDir(h.config);
  loadAll();
  refreshKnown();
  setAdminSink(() => {});
  const nodes = new NodeRegistry({ db, hubSha: () => "hubsha1111", tools: nodeTools });
  const engine = new TaskEngine({ db, h, nodes });
  setTaskRuntime({ tasks: engine, nodes });
  const api = createApi({
    db,
    blobs: h.blobs,
    hubSha: () => "hubsha1111",
    authorize,
    tasks: engine,
    node: nodeRoutes({ blobs: h.blobs, nodes, engine }),
  });
  const local = new FakeNode("local", api);

  const makeCtx = (
    src = "owner@client",
    lane = "console:main",
    turn: TurnContext = { channel: "client", surface: "client", lane },
  ): ToolCtx => {
    const run_id = `r_tt_${++runSeq}`;
    db.run(
      "INSERT INTO runs(id, lane, session_key, role, tier, status, started) VALUES (?,?,?, 'main', 'chat', 'running', ?)",
      run_id,
      lane,
      lane,
      Date.now(),
    );
    return {
      db,
      h,
      run_id,
      lane,
      src,
      col: colOf(src),
      turn,
      tasks: engine,
      taskNodes: nodes,
      replies: 0,
    };
  };

  const cleanup = () => {
    setTaskRuntime(undefined);
    db.close();
  };

  return { h, db, nodes, engine, api, local, makeCtx, cleanup };
}

test("task_start auto-binds origin_lane, origin_turn, inherits thread matter_id, keeps default permission, and supports parallel fan-out", async () => {
  const s = await setup();
  try {
    await s.local.hello();
    const now = Date.now();
    const workMatterId = Number(
      s.db.run("INSERT INTO matters(title, domain, status, opened_at) VALUES ('演示项目改造', 'work', 'active', ?)", now).lastInsertRowid,
    );
    const personalMatterId = Number(
      s.db.run("INSERT INTO matters(title, domain, status, opened_at) VALUES ('私人复盘事项', 'personal', 'active', ?)", now).lastInsertRowid,
    );
    s.db.run(
      "INSERT INTO threads(id, lane, kind, domain, title, matter_id, created_at, last_item_at) VALUES (?,?,?,?,?,?,?,?)",
      "th_work_1",
      "console:t:th_work_1",
      "matter",
      "work",
      "演示项目改造",
      workMatterId,
      now,
      now,
    );

    const startTool = toolNamed("task_start")!;
    assert.ok(startTool, "task_start must be registered");

    const ctx = s.makeCtx("owner@client", "console:t:th_work_1", {
      channel: "client",
      surface: "client",
      lane: "console:t:th_work_1",
      device_id: "dev_fake01",
    });

    // Parallel fan-out in one turn (3 concurrent task_start calls)
    const [out1, out2, out3] = await Promise.all([
      callTool(
        startTool,
        { goal: "重构检索模块", context: "先补单测再改实现，保持协议只增不减", repo: "/tmp/demo-repo-a", agent: "claude" },
        { ...ctx, call_id: "c1" },
      ),
      callTool(
        startTool,
        { goal: "调研并发限流方案", context: "对比令牌桶与漏桶，整理 1 页结论", agent: "agy" },
        { ...ctx, call_id: "c2" },
      ),
      callTool(
        startTool,
        { goal: "补充接口文档", matter_id: workMatterId, permission: "strict" },
        { ...ctx, call_id: "c3" },
      ),
    ]);

    assert.match(out1, /已派发后台任务 t1/);
    assert.match(out1, /claude/);
    assert.match(out1, new RegExp(`#${workMatterId}`));
    assert.match(out2, /已派发后台任务 t2/);
    assert.match(out2, /agy/);
    assert.match(out3, /已派发后台任务 t3/);

    await until(() => {
      const opened = s.db.all("SELECT id FROM tasks WHERE session_ref IS NOT NULL");
      return opened.length === 3;
    }, 3000, "all 3 parallel tasks opened");

    const t1 = s.db.one<any>("SELECT * FROM tasks WHERE id = 't1'")!;
    const t2 = s.db.one<any>("SELECT * FROM tasks WHERE id = 't2'")!;
    const t3 = s.db.one<any>("SELECT * FROM tasks WHERE id = 't3'")!;

    assert.equal(t1.origin_lane, "console:t:th_work_1");
    assert.equal(Number(t1.matter_id), workMatterId, "inherits matter_id from thread when omitted");
    assert.equal(t1.context, "先补单测再改实现，保持协议只增不减");
    assert.equal(JSON.parse(String(t1.origin_turn_json)).channel, "client");
    assert.equal(s.db.kvGet("task.permission:t1"), undefined, "the agent's call stores no permission of its own; the default is resolved when the session opens");

    assert.equal(t2.origin_lane, "console:t:th_work_1");
    assert.equal(Number(t2.matter_id), workMatterId);
    assert.equal(t2.agent, "agy");

    assert.equal(Number(t3.matter_id), workMatterId);
    assert.equal(s.db.kvGet("task.permission:t3"), "strict");

    // Verify context reached the node's session open prompt
    const open1 = s.local.got.find((g) => g.path === "/node/v1/sessions" && g.body.task_id === "t1")!;
    assert.ok(open1.body.prompt.includes("重构检索模块") && open1.body.prompt.includes("先补单测再改实现"));
    assert.equal(open1.body.cwd, "/tmp/demo-repo-a");
    // #295: no permission given → the settings default (models.executors.worker_permission, workspace-auto) at open time
    assert.equal(open1.body.permission, "workspace-auto");

    // Shared workbench must refuse explicit personal matter_id (§读5.1)
    const wbCtx = s.makeCtx("owner@feishu:workbench", "feishu:wb:oc_fake_wb", {
      channel: "feishu",
      surface: "feishu:workbench",
      chat: "oc_fake_wb",
    });
    const refused = await callTool(startTool, { goal: "测试私事隔离", matter_id: personalMatterId }, wbCtx);
    assert.match(refused, /^error: .*私人事项/);
  } finally {
    s.cleanup();
  }
});

test("permission column isolation: others hard-denied on all task_*, system read-only task_list only, typed gets all 5", async () => {
  const s = await setup();
  try {
    await s.local.hello();
    const allFive = ["task_start", "task_list", "task_steer", "task_stop", "task_cancel"];

    for (const name of allFive) {
      assert.ok(toolsFor("typed").some((t) => t.name === name), `typed must see ${name}`);
      assert.equal(toolsFor("others").some((t) => t.name === name), false, `others must NEVER see ${name}`);
      assert.equal(toolsForDraft("others").some((t) => t.name === name), false, `triage-draft must NEVER see ${name}`);
    }

    assert.ok(toolsFor("system").some((t) => t.name === "task_list"), "system sees read-only task_list");
    assert.ok(nodeTools().some((t) => t.name === "task_list"), "nodeTools sees read-only task_list");
    for (const writeName of ["task_start", "task_steer", "task_stop", "task_cancel"]) {
      assert.equal(toolsFor("system").some((t) => t.name === writeName), false, `system must NOT see ${writeName}`);
      assert.equal(nodeTools().some((t) => t.name === writeName), false, `nodeTools must NOT see ${writeName}`);
    }

    // Direct callTool checks for others & system
    const otherCtx = s.makeCtx("other@feishu:chat", "feishu:group:oc_fake_grp");
    for (const [name, args] of [
      ["task_start", { goal: "越权派活" }],
      ["task_list", {}],
      ["task_steer", { task_id: "t1", message: "越权插话" }],
      ["task_stop", { task_id: "t1" }],
      ["task_cancel", { task_id: "t1" }],
    ] as const) {
      const out = await callTool(toolNamed(name)!, args, otherCtx);
      assert.match(out, /^error: .*在这一轮不可用/, `others must be blocked on ${name}`);
    }

    const sysCtx = s.makeCtx("system@task", "console:main");
    for (const [name, args] of [
      ["task_start", { goal: "递归派活" }],
      ["task_steer", { task_id: "t1", message: "系统插话" }],
      ["task_stop", { task_id: "t1" }],
      ["task_cancel", { task_id: "t1" }],
    ] as const) {
      const out = await callTool(toolNamed(name)!, args, sysCtx);
      assert.match(out, /^error: .*在这一轮不可用/, `system must be blocked on ${name}`);
    }

    // task_list works in system column
    const listOut = await callTool(toolNamed("task_list")!, {}, sysCtx);
    assert.doesNotMatch(listOut, /^error:/);
    assert.match(listOut, /没有符合条件/);
  } finally {
    s.cleanup();
  }
});

test("task_list shows active, waiting card, PRs, delivery summary, hides lens & personal tasks in system col", async () => {
  const s = await setup();
  try {
    await s.local.hello();
    const now = Date.now();
    const personalMatterId = Number(
      s.db.run("INSERT INTO matters(title, domain, status, opened_at) VALUES ('私密健康跟踪', 'personal', 'active', ?)", now).lastInsertRowid,
    );

    const ctx = s.makeCtx("owner@client", "console:main");
    await callTool(toolNamed("task_start")!, { goal: "补齐单测并提交 PR", agent: "claude" }, ctx);
    await callTool(toolNamed("task_start")!, { goal: "整理个人记录", matter_id: personalMatterId, agent: "agy" }, ctx);
    await until(() => !!s.db.one("SELECT session_ref FROM tasks WHERE id = 't1'")?.session_ref);
    await until(() => !!s.db.one("SELECT session_ref FROM tasks WHERE id = 't2'")?.session_ref);

    // Seed a lens profile task that must never leak into task_list
    s.engine.registerProfile("lens", {
      offline: true,
      tools: () => [],
      call: async () => ({ text: "ok" }),
      ended: () => {},
    });
    const lensRow = s.engine.start({ goal: "绝密命盘解读问题", profile: "lens", agent: "claude" });
    const lensId = String(lensRow.id);

    // Complete t1 with submit_report + PR
    await s.local.events("t1", 1, [
      { k: "pr", url: "https://github.com/example/demo/pull/42", number: 42, repo: "example/demo", branch: "feat/demo" },
    ]);
    await s.local.post("/node/v1/tool-calls", {
      task_id: "t1",
      attempt: 1,
      tool_call_id: "tc_rep_1",
      name: "submit_report",
      args: { summary: `全部单测已通过（含密钥测试 ${SECRET}）` },
    });
    await s.local.events("t1", 1, [{ k: "turn_end", stop: "done" }]);

    // Put t2 in waiting state with a pending glance card
    await s.local.post("/node/v1/permissions", {
      task_id: "t2",
      attempt: 1,
      request_id: "req_p2",
      kind: "permission",
      title: "确认写入文件",
      detail: { command: "echo hi" },
      options: [{ id: "allow", label: "允许" }, { id: "reject", label: "拒绝", kind: "reject" }],
    });

    const typedList = await callTool(toolNamed("task_list")!, { status: "all", limit: 10 }, ctx);
    assert.match(typedList, /\*\*t1\*\* \[已完成 \(done\)\]/);
    assert.match(typedList, /https:\/\/github\.com\/example\/demo\/pull\/42/);
    assert.match(typedList, /全部单测已通过/);
    assert.ok(!typedList.includes(SECRET), "task_list output must redact secrets");
    assert.match(typedList, /\*\*t2\*\* \[等待用户处理 \(waiting\)\]/);
    assert.match(typedList, /待用户处理：权限卡 #\d+/);
    assert.ok(!typedList.includes(lensId) && !typedList.includes("绝密命盘"), "lens task must stay excluded");

    const openOnly = await callTool(toolNamed("task_list")!, { status: "open" }, ctx);
    assert.ok(openOnly.includes("t2") && !openOnly.includes("t1"));

    // System column sees work task t1, never personal-matter task t2 or lens task
    const sysList = await callTool(toolNamed("task_list")!, { status: "all" }, s.makeCtx("system@task", "console:main"));
    assert.ok(sysList.includes("t1"), "system col sees non-personal task t1");
    assert.ok(!sysList.includes("整理个人记录"), "system col hides personal-matter task t2");
    assert.ok(!sysList.includes("绝密命盘"), "system col hides lens task");
  } finally {
    s.cleanup();
  }
});

test("task_steer, task_stop, task_cancel reuse TaskEngine and task_steer never refuses open user cards", async () => {
  const s = await setup();
  try {
    await s.local.hello();
    const ctx = s.makeCtx("owner@client", "console:main");
    await callTool(toolNamed("task_start")!, { goal: "执行重构任务", agent: "claude" }, ctx);
    await until(() => !!s.db.one("SELECT session_ref FROM tasks WHERE id = 't1'")?.session_ref);

    // 1. task_steer while running → live steer RPC
    const steerOk = await callTool(toolNamed("task_steer")!, { task_id: "t1", message: "顺便跑一下 lint" }, ctx);
    assert.match(steerOk, /实时插话/);
    assert.ok(s.local.got.some((g) => /\/steer$/.test(g.path) && g.body.text === "顺便跑一下 lint"));

    // 2. task_steer while waiting on a permission card → MUST NOT refuse the user's card (§办3.3/§办3.4)
    const permRes = await s.local.post("/node/v1/permissions", {
      task_id: "t1",
      attempt: 1,
      request_id: "req_guard_1",
      kind: "permission",
      title: "是否执行迁移脚本",
      detail: { command: "npm run migrate" },
      options: [{ id: "allow", label: "允许" }, { id: "reject", label: "拒绝", kind: "reject" }],
    });
    const apprId = Number((permRes.body as any).approval_id);
    const steerWaiting = await callTool(toolNamed("task_steer")!, { task_id: "t1", message: "等批完再继续" }, ctx);
    assert.match(steerWaiting, /不可代答或拒掉卡片/);
    assert.equal(
      s.db.one<{ status: string }>("SELECT status FROM approvals WHERE id = ?", apprId)!.status,
      "pending",
      "open permission card must remain pending when main agent calls task_steer",
    );
    assert.equal(s.db.one<{ status: string }>("SELECT status FROM tasks WHERE id = 't1'")!.status, "waiting");

    // 3. task_stop → interrupts current turn
    const stopOut = await callTool(toolNamed("task_stop")!, { task_id: "t1" }, ctx);
    assert.match(stopOut, /已停止任务 t1 当前轮次/);
    assert.ok(s.local.got.some((g) => /\/interrupt$/.test(g.path)));

    // 4. task_cancel → cancels task cleanly
    const cancelOut = await callTool(toolNamed("task_cancel")!, { task_id: "t1" }, ctx);
    assert.match(cancelOut, /已取消任务 t1/);
    assert.equal(s.db.one<{ status: string }>("SELECT status FROM tasks WHERE id = 't1'")!.status, "cancelled");
  } finally {
    s.cleanup();
  }
});

test("liveTasksSection & systemPrompt inject nodes/executors, active tasks, PD-04 guidance (zero secrets, empty for others, PD-02 wording)", async () => {
  const s = await setup();
  try {
    await s.local.hello({
      agents: [{ kind: "agy", version: "1.0" }, { kind: "claude", version: "1.0" }, { kind: "codex", version: "1.0" }],
    });
    const ctx = s.makeCtx("owner@client", "console:main");
    await callTool(toolNamed("task_start")!, { goal: `排查性能瓶颈 ${SECRET}`, agent: "agy" }, ctx);
    await until(() => !!s.db.one("SELECT session_ref FROM tasks WHERE id = 't1'")?.session_ref);

    // others strictly returns empty string ""
    assert.equal(liveTasksSection(s.db, s.nodes, "others"), "");

    const sec = liveTasksSection(s.db, s.nodes, "typed");
    assert.match(sec, /# 当前节点与后台任务态势/);
    assert.match(sec, /local（本机）: agy \/ claude \/ codex/);
    assert.match(sec, /t1 \[运行中 · local\/agy · 已耗时 /);
    assert.match(sec, /排查性能瓶颈/);
    assert.ok(!sec.includes(SECRET), "liveTasksSection must redact secrets");
    assert.ok(!sec.includes("主人"), "PD-02 forbids 主人");

    const typedPrompt = systemPrompt({
      files: [],
      turn: { channel: "client", surface: "client", lane: "console:main" },
      src: "owner@client",
      col: "typed",
      lane: "console:main",
      tasks: sec,
    });
    assert.match(typedPrompt, /# 大秘书与后台任务分工/);
    assert.match(typedPrompt, /task_start/);
    assert.match(typedPrompt, /# 当前节点与后台任务态势/);
    assert.ok(!typedPrompt.includes("主人"), "PD-02 forbids 主人 in systemPrompt");

    const othersPrompt = systemPrompt({
      files: [],
      turn: { channel: "feishu", surface: "feishu:chat", chat: "oc_fake_other" },
      src: "other@feishu:chat",
      col: "others",
      lane: "feishu:group:oc_fake_other",
      tasks: liveTasksSection(s.db, s.nodes, "others"),
    });
    assert.ok(!othersPrompt.includes("# 大秘书与后台任务分工"));
    assert.ok(!othersPrompt.includes("# 当前节点与后台任务态势"));
    assert.ok(!othersPrompt.includes("task_start"));
  } finally {
    s.cleanup();
  }
});

test("handleTurnEnd auto-ingests task_done wake-up into origin_lane (done, assistant fallback, failed, stop/lens skip, idempotent) and wakes Dispatcher without loops", async () => {
  const s = await setup();
  const seenRuns: { lane: string; src: string; col: string; input: string; toolNames: string[] }[] = [];
  const fakeRunner: Runner = {
    async run(o: RunOpts): Promise<RunResult> {
      seenRuns.push({
        lane: o.lane,
        src: o.ctx.src,
        col: o.ctx.col,
        input: o.input,
        toolNames: o.tools.map((t) => t.name),
      });
      const reply = `收到回告，已向用户同步进展（${o.input.slice(0, 24)}）`;
      o.onItem?.({ k: "message", text: reply });
      return {
        output: reply,
        fullText: reply,
        session_ref: `sess-${seenRuns.length}`,
        stop: "done",
        usage: { input: 10, output: 10, cacheRead: 0, cacheWrite: 0 },
        tools: [],
        undelivered: [],
      };
    },
    async steer() { return false; },
  };

  const dispatcher = new Dispatcher({
    db: s.db,
    h: s.h,
    runner: fakeRunner,
    nodes: s.nodes,
    tasks: s.engine,
  });
  dispatcher.start(5_000);

  try {
    await s.local.hello();
    const originLane = "console:t:th_main_sec";
    const ctx = s.makeCtx("owner@client", originLane, {
      channel: "client",
      surface: "client",
      lane: originLane,
      device_id: "dev_fake01",
    });

    // Case 1: done with submit_report + PR → wakes origin_lane main agent via Dispatcher
    await callTool(toolNamed("task_start")!, { goal: "完成核心重构", agent: "claude" }, ctx);
    await until(() => !!s.db.one("SELECT session_ref FROM tasks WHERE id = 't1'")?.session_ref);
    await s.local.events("t1", 1, [
      { k: "pr", url: "https://github.com/example/demo/pull/186", number: 186, repo: "example/demo", branch: "ut/demo" },
    ]);
    await s.local.post("/node/v1/tool-calls", {
      task_id: "t1",
      attempt: 1,
      tool_call_id: "tc_done_1",
      name: "submit_report",
      args: { summary: "核心重构已完成并通过 120 条单测" },
    });
    await s.local.events("t1", 1, [{ k: "turn_end", stop: "done" }]);

    await until(() => seenRuns.length === 1, 4000, "first task_done wake-up run");
    await dispatcher.idle();

    const r1 = seenRuns[0]!;
    assert.equal(r1.lane, originLane);
    assert.equal(r1.src, "system@task");
    assert.equal(r1.col, "system");
    assert.match(r1.input, /【后台任务完成】任务 t1/);
    assert.match(r1.input, /核心重构已完成并通过 120 条单测/);
    assert.match(r1.input, /https:\/\/github\.com\/example\/demo\/pull\/186/);
    assert.ok(r1.toolNames.includes("task_list"), "wake-up run may inspect sibling tasks via read-only task_list");
    assert.ok(!r1.toolNames.includes("task_start"), "wake-up run must NOT see task_start (prevents recursion loop)");

    const inbox1 = s.db.one<any>(
      "SELECT * FROM inbox WHERE source = 'task_done' AND source_msg_id = 'task:t1:attempt:1:turn:1:done'",
    )!;
    assert.ok(inbox1, "exact idempotent source_msg_id must exist");
    assert.equal(inbox1.kind, "task");
    assert.equal(inbox1.lane, originLane);
    assert.equal(inbox1.status, "done");

    const outbox1 = s.db.one<any>("SELECT * FROM outbox WHERE lane = ? ORDER BY id DESC LIMIT 1", originLane)!;
    assert.equal(outbox1.channel, "client", "reply routes back to original client conversation");
    assert.match(String(outbox1.payload), /收到回告/);

    // Idempotency: re-invoking notifyOriginLaneOnTaskEnd for same (t1, attempt=1, turn=1, done) is a strict no-op
    const dupWritten = notifyOriginLaneOnTaskEnd(
      { d: { db: s.db, h: s.h, nodes: s.nodes }, stopping: new Set(), inFlightOps: new Set(), text: new Map(), profiles: new Map() },
      "t1",
      1,
      1,
      "done",
    );
    assert.equal(dupWritten, false, "duplicate notification for same attempt/turn/status must be deduplicated");
    assert.equal(
      s.db.one<{ n: number }>("SELECT COUNT(*) AS n FROM inbox WHERE source = 'task_done' AND source_msg_id = 'task:t1:attempt:1:turn:1:done'")!.n,
      1,
    );

    // Turn 2 on same task via task_steer produces a fresh wake-up with turn:2
    await callTool(toolNamed("task_steer")!, { task_id: "t1", message: "再补一条文档" }, ctx);
    await s.engine.idle();
    await until(() => Number(s.db.one<{ turn: number }>("SELECT turn FROM tasks WHERE id = 't1'")!.turn) === 2);
    await s.local.events("t1", 1, [
      { k: "message", item: "m_t2", text: "文档也补好了" },
      { k: "turn_end", stop: "done" },
    ]);
    await until(() => seenRuns.length === 2, 4000, "second turn wake-up run");
    await dispatcher.idle();
    assert.ok(
      s.db.one("SELECT 1 FROM inbox WHERE source = 'task_done' AND source_msg_id = 'task:t1:attempt:1:turn:2:done'"),
      "subsequent turn must get its own idempotent source_msg_id",
    );

    // Case 2: done WITHOUT submit_report falls back to latest assistant text
    await callTool(toolNamed("task_start")!, { goal: "调研第三方库版本", agent: "agy" }, ctx);
    await until(() => !!s.db.one("SELECT session_ref FROM tasks WHERE id = 't2'")?.session_ref);
    await s.local.events("t2", 1, [
      { k: "message", item: "m2", text: "最新稳定版是 v2.4.1，无破坏性变更。" },
      { k: "turn_end", stop: "done" },
    ]);
    await until(() => seenRuns.length === 3, 4000, "assistant fallback wake-up run");
    await dispatcher.idle();
    assert.match(seenRuns[2]!.input, /最新稳定版是 v2\.4\.1/);

    // Case 3: failed task wakes origin_lane with error summary
    await callTool(toolNamed("task_start")!, { goal: "跑全量集成构建", agent: "claude" }, ctx);
    await until(() => !!s.db.one("SELECT session_ref FROM tasks WHERE id = 't3'")?.session_ref);
    await s.local.events("t3", 1, [{ k: "turn_end", stop: "error", error: `编译失败：缺少依赖 ${SECRET}` }]);
    await until(() => seenRuns.length === 4, 4000, "failed task wake-up run");
    await dispatcher.idle();
    assert.match(seenRuns[3]!.input, /【后台任务失败】任务 t3/);
    assert.match(seenRuns[3]!.input, /编译失败：缺少依赖/);
    assert.ok(!seenRuns[3]!.input.includes(SECRET), "error summary must be redacted");
    assert.ok(
      s.db.one("SELECT 1 FROM inbox WHERE source = 'task_done' AND source_msg_id = 'task:t3:attempt:1:turn:1:failed'"),
    );

    // Case 4: user-initiated task_stop (interrupted + mine) must NOT send a false done wake-up
    await callTool(toolNamed("task_start")!, { goal: "长耗时批量扫描", agent: "claude" }, ctx);
    await until(() => !!s.db.one("SELECT session_ref FROM tasks WHERE id = 't4'")?.session_ref);
    await callTool(toolNamed("task_stop")!, { task_id: "t4" }, ctx);
    await s.local.events("t4", 1, [{ k: "turn_end", stop: "interrupted" }]);
    assert.equal(
      s.db.one("SELECT 1 FROM inbox WHERE source = 'task_done' AND source_msg_id LIKE 'task:t4:%'"),
      undefined,
      "manual stop must not emit task_done wake-up",
    );

    // Case 5: lens profile task with origin_lane must NEVER emit task_done wake-up
    s.engine.registerProfile("lens", {
      offline: true,
      tools: () => [],
      call: async () => ({ text: "ok" }),
      ended: () => {},
    });
    const lensRow = s.engine.start({ goal: "镜头推演", profile: "lens", origin_lane: originLane, agent: "claude" });
    const lensId = String(lensRow.id);
    await until(() => !!s.db.one("SELECT session_ref FROM tasks WHERE id = ?", lensId)?.session_ref);
    await s.local.events(lensId, 1, [{ k: "turn_end", stop: "done" }]);
    assert.equal(
      s.db.one("SELECT 1 FROM inbox WHERE source = 'task_done' AND source_msg_id LIKE ?", `task:${lensId}:%`),
      undefined,
      "lens task must never emit task_done",
    );

    // Case 6: task without origin_lane or with task:* origin_lane must not emit task_done
    const noOrigin = s.engine.start({ goal: "后台自检任务", agent: "claude" });
    const noOriginId = String(noOrigin.id);
    await until(() => !!s.db.one("SELECT session_ref FROM tasks WHERE id = ?", noOriginId)?.session_ref);
    await s.local.events(noOriginId, 1, [{ k: "turn_end", stop: "done" }]);
    assert.equal(
      s.db.one("SELECT 1 FROM inbox WHERE source = 'task_done' AND source_msg_id LIKE ?", `task:${noOriginId}:%`),
      undefined,
    );

    const taskLaneOrigin = s.engine.start({ goal: "嵌套任务护栏测试", origin_lane: "task:t1", agent: "claude" });
    const taskLaneId = String(taskLaneOrigin.id);
    await until(() => !!s.db.one("SELECT session_ref FROM tasks WHERE id = ?", taskLaneId)?.session_ref);
    await s.local.events(taskLaneId, 1, [{ k: "turn_end", stop: "done" }]);
    assert.equal(
      s.db.one("SELECT 1 FROM inbox WHERE source = 'task_done' AND source_msg_id LIKE ?", `task:${taskLaneId}:%`),
      undefined,
      "origin_lane starting with task: must be blocked to prevent loops",
    );

    await dispatcher.idle();
    assert.equal(seenRuns.length, 4, "no unexpected extra wake-ups");
  } finally {
    await dispatcher.stop(2000);
    s.cleanup();
  }
});
