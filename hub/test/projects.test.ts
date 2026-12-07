// PD-08 M1 (#307): v7 -> v8 migration, /api/v1/projects CRUD + change_log + bootstrap,
// thread/task project_id inheritance (including workspace_path / node_id / default_executor fallback),
// companion task thread binding, and §读5.1 personal Project isolation. Fictional data only.
import { describe, it } from "node:test";
import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { readFileSync } from "node:fs";
import type { Frame, Req, Res } from "../../protocol/frames.ts";
import type { Hello } from "../../protocol/node/hello.ts";
import { ENTITY_DATA, Project, Task, Thread } from "../../protocol/api/entities.ts";
import { ProjectRes, ProjectsRes } from "../../protocol/api/projects.ts";
import { BootstrapRes } from "../../protocol/api/stream.ts";
import { Conflict, ThreadRes } from "../../protocol/api/write.ts";
import { PROTOCOL } from "../../protocol/version.ts";
import { ambientHome, tempHome } from "./helpers.ts";
import { createApi, type DispatchCaller } from "../src/api/index.ts";
import { findProjectByFeishuChatId, listProjectsForLane } from "../src/api/project-routes.ts";
import type { Conn } from "../src/api/pump.ts";
import { loadAll, useConfigDir } from "../src/config/load.ts";
import { Db } from "../src/db/db.ts";
import { LATEST, MIGRATIONS, migrate } from "../src/db/migrate.ts";
import { authorize } from "../src/link/roles.ts";
import type { NodePeer } from "../src/link/session.ts";
import { setAdminSink } from "../src/notify.ts";
import { liveTasksSection } from "../src/runner/prompt.ts";
import { TaskEngine } from "../src/tasks/engine.ts";
import { nodeRoutes } from "../src/tasks/node-api.ts";
import { NodeRegistry } from "../src/tasks/nodes.ts";
import { nodeTools } from "../src/tasks/tools.ts";
import { registerBuiltinTools } from "../src/tools/builtin.ts";
import { refreshKnown } from "../src/tools/redact.ts";
import { callTool, toolNamed, type ToolCtx } from "../src/tools/registry.ts";
import { registerTaskTools, setTaskRuntime } from "../src/tools/tasks.ts";
import { colOf, type TurnContext } from "../src/turn.ts";

registerBuiltinTools();
registerTaskTools();

const CLIENT: DispatchCaller = { device_id: "a".repeat(64), role: "client" };
const NODE_CALLER: DispatchCaller = { device_id: "b".repeat(64), role: "node" };

let reqSeq = 0;
const opId = () => `op_prj_${randomBytes(6).toString("hex")}`;
const req = (
  method: Req["method"],
  path: string,
  opts: { body?: unknown; query?: Record<string, string>; client_op_id?: string | null } = {},
): Req => ({
  t: "req",
  id: ++reqSeq,
  method,
  path,
  ...(opts.query ? { query: opts.query } : {}),
  ...(opts.body !== undefined ? { body: opts.body } : {}),
  ...(opts.client_op_id === null ? {} : { client_op_id: opts.client_op_id ?? opId() }),
});

class FakeConn implements Conn {
  frames: Frame[] = [];
  send(f: Frame) { this.frames.push(f); }
  writable() { return true; }
}

class FakeNode implements NodePeer {
  readonly id: string;
  readonly got: { method: string; path: string; body: any }[] = [];
  #api: ReturnType<typeof createApi>;
  #n = 1;

  constructor(id: string, api: ReturnType<typeof createApi>) {
    this.id = id;
    this.#api = api;
  }

  async request(method: Req["method"], path: string, body: any): Promise<Res> {
    this.got.push({ method, path, body });
    if (method === "POST" && path === "/node/v1/sessions") {
      return {
        t: "res",
        id: 0,
        status: 200,
        body: { session_ref: `sess-${this.id}-${body.task_id}`, workdir: body.cwd ?? "/tmp/default-cwd" },
      };
    }
    return { t: "res", id: 0, status: 200, body: {} };
  }

  hello(extra: Partial<Hello> = {}) {
    return this.#api.dispatch(
      {
        t: "req",
        id: this.#n++,
        method: "POST",
        path: "/node/v1/hello",
        body: {
          version: PROTOCOL.current,
          sha: "nodesha0001",
          os: "darwin",
          agents: [
            { kind: "agy", version: "1.0.0" },
            { kind: "claude", version: "1.0.0" },
            { kind: "codex", version: "1.0.0" },
          ],
          capabilities: {
            agy: { steer: true, resume: true, permissions: true, ask: true },
            claude: { steer: true, resume: true, permissions: true, ask: true },
            codex: { steer: true, resume: true, permissions: true, ask: true },
          },
          quotas: {},
          cwd: "/tmp/demo-ws",
          app_version: "0.5.0",
          sessions: [],
          ...extra,
        },
      } as Req,
      { device_id: this.id, role: "node", peer: this },
    );
  }
}

async function until(fn: () => boolean, ms = 3000, label = "condition") {
  const end = Date.now() + ms;
  while (!fn()) {
    if (Date.now() > end) throw new Error(`timed out waiting for ${label}`);
    await new Promise((r) => setTimeout(r, 15));
  }
}

async function setupEnv(tag: string) {
  const { h, db } = await ambientHome(
    tag,
    {
      "people.yaml": "owner:\n  name: 测试用户\n",
      "specialists.yaml": [
        "specialists:",
        "  - id: work-reviewer",
        "    name: 代码审查官",
        "    description: 只读工作域审查",
        "    instructions: 仅检查代码与接口契约。",
        "    domain: work",
        "    readonly: true",
        "    agent: claude",
        "    enabled: true",
        "",
      ].join("\n"),
    },
  );
  useConfigDir(h.config);
  loadAll();
  refreshKnown();
  setAdminSink(() => {});
  const nodes = new NodeRegistry({ db, hubSha: () => "hubsha_prj", tools: nodeTools });
  const engine = new TaskEngine({ db, h, nodes });
  setTaskRuntime({ tasks: engine, nodes });
  const api = createApi({
    db,
    blobs: h.blobs,
    home: h,
    hubSha: () => "hubsha_prj",
    authorize,
    tasks: engine,
    node: nodeRoutes({ blobs: h.blobs, nodes, engine }),
    pump: { tickMs: 20, beatMs: 0 },
  });
  const local = new FakeNode("local", api);

  let runCounter = 0;
  const makeCtx = (
    src = "owner@client",
    lane = "console:main",
    turn: TurnContext = { channel: "client", surface: "client", lane },
  ): ToolCtx => {
    const run_id = `r_prj_${++runCounter}`;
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

  return {
    h,
    db,
    nodes,
    engine,
    api,
    local,
    makeCtx,
    cleanup() {
      setTaskRuntime(undefined);
      useConfigDir(undefined);
      api.stop();
      db.close();
    },
  };
}

describe("PD-08 M1 (#307): Project container model", () => {
  it("migrates cleanly from v7 to v8 without touching existing matters", () => {
    const h = tempHome("v7-to-v8");
    const db = new Db(h.db);
    try {
      // Apply v1..v7 explicitly to simulate a pre-v8 production database
      for (const m of MIGRATIONS.filter((x) => x.version <= 7)) {
        const sql = readFileSync(new URL(`../src/db/${m.file}`, import.meta.url), "utf8");
        db.tx(() => {
          db.raw.exec(sql);
          db.raw.exec(`PRAGMA user_version = ${m.version}`);
        });
      }
      assert.equal(db.userVersion(), 7);

      const now = Date.now();
      db.run("INSERT INTO matters(title, domain, status, opened_at) VALUES ('存量工作事项 A', 'work', 'active', ?)", now);
      db.run("INSERT INTO matters(title, domain, status, opened_at) VALUES ('存量生活事项 B', 'personal', 'open', ?)", now);
      db.run(
        "INSERT INTO threads(id, lane, kind, domain, title, created_at, last_item_at) VALUES ('th_pre_v8', 'console:t:th_pre_v8', 'general', 'work', '升级前对话', ?, ?)",
        now,
        now,
      );
      db.run(
        "INSERT INTO tasks(id, goal, status, ts) VALUES ('t_pre_v8', '升级前任务', 'done', ?)",
        now,
      );

      const res = migrate(db);
      assert.deepEqual(res, { from: 7, to: LATEST });
      assert.equal(LATEST, 8);

      // Existing matters must remain 100% untouched and NEVER auto-imported into projects
      const matters = db
        .all<{ title: string; domain: string; status: string }>(
          "SELECT title, domain, status FROM matters ORDER BY id ASC",
        )
        .map((r) => ({ ...r }));
      assert.deepEqual(matters, [
        { title: "存量工作事项 A", domain: "work", status: "active" },
        { title: "存量生活事项 B", domain: "personal", status: "open" },
      ]);
      assert.equal(db.one<{ n: number }>("SELECT COUNT(*) AS n FROM projects")!.n, 0);

      // Existing threads and tasks receive nullable project_id = null
      assert.equal(db.one<{ project_id: string | null }>("SELECT project_id FROM threads WHERE id = 'th_pre_v8'")!.project_id, null);
      assert.equal(db.one<{ project_id: string | null }>("SELECT project_id FROM tasks WHERE id = 't_pre_v8'")!.project_id, null);

      // Indexes exist
      const idxNames = new Set(
        db.all<{ name: string }>("SELECT name FROM sqlite_master WHERE type = 'index'").map((r) => r.name),
      );
      assert.ok(idxNames.has("idx_projects_status_sort"));
      assert.ok(idxNames.has("idx_threads_project_id"));
      assert.ok(idxNames.has("idx_tasks_project_id"));
    } finally {
      db.close();
    }
  });

  it("supports /api/v1/projects CRUD, client_op_id idempotency, change_log stream push, and bootstrap snapshot", async () => {
    const s = await setupEnv("prj-crud");
    try {
      const conn = new FakeConn();
      const openStream = await s.api.dispatch(
        req("POST", "/api/v1/stream", { body: { after: 0 }, client_op_id: null }),
        { ...CLIENT, conn },
      );
      assert.equal(openStream.status, 200);
      s.api.pump.tick();

      // Node role is forbidden
      const nodeDenied = await s.api.dispatch(req("GET", "/api/v1/projects", { client_op_id: null }), NODE_CALLER);
      assert.equal(nodeDenied.status, 403);

      // POST /api/v1/projects (idempotent on client_op_id)
      const createOp = opId();
      const createBody = {
        name: "UnTread 核心底座",
        domain: "work",
        workspace_path: "/tmp/demo-untread",
        node_id: "local",
        default_executor: "claude",
        feishu_chat_ids: ["oc_fake_grp_1", "oc_fake_grp_1", "oc_fake_grp_2"],
        sort_order: 1,
      };
      const c1 = await s.api.dispatch(req("POST", "/api/v1/projects", { body: createBody, client_op_id: createOp }), CLIENT);
      assert.equal(c1.status, 200);
      assert.ok((c1.seq ?? 0) > 0);
      const p1 = ProjectRes.parse(c1.body).project;
      assert.equal(p1.name, "UnTread 核心底座");
      assert.equal(p1.domain, "work");
      assert.equal(p1.workspace_path, "/tmp/demo-untread");
      assert.equal(p1.node_id, "local");
      assert.equal(p1.default_executor, "claude");
      assert.deepEqual(p1.feishu_chat_ids, ["oc_fake_grp_1", "oc_fake_grp_2"]);
      assert.equal(p1.status, "active");

      // Replay with same client_op_id returns exact same project and seq
      const c1Replay = await s.api.dispatch(req("POST", "/api/v1/projects", { body: createBody, client_op_id: createOp }), CLIENT);
      assert.deepEqual([c1Replay.status, c1Replay.body, c1Replay.seq], [c1.status, c1.body, c1.seq]);

      // Different body with same client_op_id -> 409
      const c1Conflict = await s.api.dispatch(
        req("POST", "/api/v1/projects", { body: { name: "另一个项目" }, client_op_id: createOp }),
        CLIENT,
      );
      assert.equal(c1Conflict.status, 409);

      // Create second project (default domain = work)
      const c2 = await s.api.dispatch(
        req("POST", "/api/v1/projects", { body: { name: "文档站点", sort_order: 5 } }),
        CLIENT,
      );
      assert.equal(c2.status, 200);
      const p2 = ProjectRes.parse(c2.body).project;
      assert.equal(p2.domain, "work");

      // Bootstrap includes active projects ordered by sort_order
      const bootRes = await s.api.dispatch(req("POST", "/api/v1/bootstrap", { body: {}, client_op_id: null }), CLIENT);
      assert.equal(bootRes.status, 200);
      const boot = BootstrapRes.parse(bootRes.body);
      assert.deepEqual(boot.projects?.map((x) => x.id), [p1.id, p2.id]);

      // Pump delivers project upsert events to connected client
      s.api.pump.tick();
      const projectEvs = conn.frames.filter((f): f is Extract<Frame, { t: "ev" }> => f.t === "ev" && f.entity === "project");
      assert.ok(projectEvs.some((e) => e.id === p1.id && ENTITY_DATA.project.parse(e.data).name === "UnTread 核心底座"));
      assert.ok(projectEvs.some((e) => e.id === p2.id));

      // PATCH /api/v1/projects/:id
      const patchRes = await s.api.dispatch(
        req("PATCH", `/api/v1/projects/${p1.id}`, {
          body: { name: "UnTread 架构底座", default_executor: "codex", sort_order: 2 },
        }),
        CLIENT,
      );
      assert.equal(patchRes.status, 200);
      const patched = ProjectRes.parse(patchRes.body).project;
      assert.equal(patched.name, "UnTread 架构底座");
      assert.equal(patched.default_executor, "codex");
      assert.equal(patched.sort_order, 2);

      // POST /api/v1/projects/:id/archive
      const archRes = await s.api.dispatch(req("POST", `/api/v1/projects/${p2.id}/archive`, { body: {} }), CLIENT);
      assert.equal(archRes.status, 200);
      assert.equal(ProjectRes.parse(archRes.body).project.status, "archived");

      // GET /api/v1/projects?status=active|archived|all
      const activeList = ProjectsRes.parse(
        (await s.api.dispatch(req("GET", "/api/v1/projects", { query: { status: "active" }, client_op_id: null }), CLIENT)).body,
      );
      assert.deepEqual(activeList.projects.map((p) => p.id), [p1.id]);

      const archivedList = ProjectsRes.parse(
        (await s.api.dispatch(req("GET", "/api/v1/projects", { query: { status: "archived" }, client_op_id: null }), CLIENT)).body,
      );
      assert.deepEqual(archivedList.projects.map((p) => p.id), [p2.id]);

      const allList = ProjectsRes.parse(
        (await s.api.dispatch(req("GET", "/api/v1/projects", { query: { status: "all" }, client_op_id: null }), CLIENT)).body,
      );
      assert.equal(allList.projects.length, 2);

      // Bootstrap excludes archived project; stream carries the archived update
      const bootAfter = BootstrapRes.parse(
        (await s.api.dispatch(req("POST", "/api/v1/bootstrap", { body: {}, client_op_id: null }), CLIENT)).body,
      );
      assert.deepEqual(bootAfter.projects?.map((x) => x.id), [p1.id]);

      s.api.pump.tick();
      const archEv = conn.frames.findLast(
        (f): f is Extract<Frame, { t: "ev" }> => f.t === "ev" && f.entity === "project" && f.id === p2.id,
      );
      assert.ok(archEv && Project.parse(archEv.data).status === "archived");

      // 404 on unknown project id
      assert.equal((await s.api.dispatch(req("PATCH", "/api/v1/projects/prj_missing", { body: { name: "x" } }), CLIENT)).status, 404);
      assert.equal((await s.api.dispatch(req("POST", "/api/v1/projects/prj_missing/archive", { body: {} }), CLIENT)).status, 404);
    } finally {
      s.cleanup();
    }
  });

  it("auto-inherits project_id, workspace_path, node_id, default_executor on task_start and POST /api/v1/tasks without overriding explicit args or widening permissions", async () => {
    const s = await setupEnv("prj-inherit");
    try {
      await s.local.hello();
      const remoteNodeId = "r".repeat(64);
      s.db.run(
        "INSERT INTO devices(id, role, name, public_key, created_at) VALUES (?, 'node', 'MacStudio', ?, ?)",
        remoteNodeId,
        Buffer.alloc(32, 9),
        Date.now(),
      );
      const remote = new FakeNode(remoteNodeId, s.api);
      await remote.hello({
        agents: [{ kind: "codex", version: "1.0.0" }, { kind: "claude", version: "1.0.0" }],
        capabilities: {
          codex: { steer: true, resume: true, permissions: true, ask: true },
          claude: { steer: true, resume: true, permissions: true, ask: true },
        },
      });

      // Create Project bound to remoteNodeId, workspace_path, and default_executor = codex
      const pRes = await s.api.dispatch(
        req("POST", "/api/v1/projects", {
          body: {
            name: "核心研发仓",
            domain: "work",
            workspace_path: "/workspace/core-repo",
            node_id: remoteNodeId,
            default_executor: "codex",
          },
        }),
        CLIENT,
      );
      assert.equal(pRes.status, 200);
      const project = ProjectRes.parse(pRes.body).project;

      // Create thread under the project via POST /api/v1/threads
      const tCreateRes = await s.api.dispatch(
        req("POST", "/api/v1/threads", { body: { title: "架构讨论", project_id: project.id } }),
        CLIENT,
      );
      assert.equal(tCreateRes.status, 200);
      const thread = ThreadRes.parse(tCreateRes.body).thread;
      assert.equal(thread.project_id, project.id);
      assert.equal(thread.domain, "work");

      // 1) Main agent calls task_start from that thread omitting repo/node/agent/project_id -> inherits all defaults!
      const ctx = s.makeCtx("owner@client", thread.lane, {
        channel: "client",
        surface: "client",
        lane: thread.lane,
        device_id: CLIENT.device_id,
      });
      const out1 = await callTool(
        toolNamed("task_start")!,
        { goal: "补齐项目容器单测" },
        ctx,
      );
      assert.match(out1, /已派发后台任务 t1/);
      assert.match(out1, /核心研发仓/);
      await until(() => !!s.db.one("SELECT session_ref FROM tasks WHERE id = 't1'")?.session_ref);

      const t1Res = await s.api.dispatch(req("GET", "/api/v1/tasks/t1", { client_op_id: null }), CLIENT);
      const t1Api = Task.parse((t1Res.body as { task: unknown }).task);
      assert.equal(t1Api.project_id, project.id);
      assert.equal(t1Api.repo, "/workspace/core-repo");
      assert.equal(t1Api.workdir, "/workspace/core-repo");
      assert.equal(t1Api.node, remoteNodeId);
      assert.equal(t1Api.agent, "codex");
      assert.equal(s.db.kvGet("task.permission:t1"), undefined, "must NEVER widen or inject default permission");

      // Companion task thread (kind='task') MUST automatically have threads.project_id = project.id
      const taskThread1 = s.db.one<any>("SELECT * FROM threads WHERE lane = 'task:t1'")!;
      assert.ok(taskThread1, "companion task thread created");
      assert.equal(taskThread1.kind, "task");
      assert.equal(taskThread1.project_id, project.id);

      // 2) Explicit args MUST NOT be overridden by Project defaults
      const out2 = await callTool(
        toolNamed("task_start")!,
        { goal: "独立目录验证", repo: "/workspace/override-repo", node: "local", agent: "agy" },
        ctx,
      );
      assert.match(out2, /已派发后台任务 t2/);
      await until(() => !!s.db.one("SELECT session_ref FROM tasks WHERE id = 't2'")?.session_ref);

      const t2Res = await s.api.dispatch(req("GET", "/api/v1/tasks/t2", { client_op_id: null }), CLIENT);
      const t2Api = Task.parse((t2Res.body as { task: unknown }).task);
      assert.equal(t2Api.project_id, project.id, "project_id still inherited");
      assert.equal(t2Api.repo, "/workspace/override-repo", "explicit repo preserved");
      assert.equal(t2Api.node, "local", "explicit node preserved");
      assert.equal(t2Api.agent, "agy", "explicit agent preserved");

      // 3) POST /api/v1/tasks with origin_lane inherits project_id & defaults too
      const apiTaskRes = await s.api.dispatch(
        req("POST", "/api/v1/tasks", { body: { goal: "API 发起任务继承测试", origin_lane: thread.lane } }),
        CLIENT,
      );
      assert.equal(apiTaskRes.status, 200);
      const t3 = Task.parse((apiTaskRes.body as { task: unknown }).task);
      assert.equal(t3.project_id, project.id);
      assert.equal(t3.repo, "/workspace/core-repo");
      assert.equal(t3.node, remoteNodeId);
      assert.equal(t3.agent, "codex");
      assert.equal(s.db.one<{ project_id: string | null }>("SELECT project_id FROM threads WHERE lane = ?", `task:${t3.id}`)!.project_id, project.id);

      // 4) POST /api/v1/tasks with explicit project_id: null disables inheritance; invalid project_id -> 404
      const uncatTaskRes = await s.api.dispatch(
        req("POST", "/api/v1/tasks", { body: { goal: "显式不归属项目", origin_lane: thread.lane, project_id: null } }),
        CLIENT,
      );
      assert.equal(uncatTaskRes.status, 200);
      const t4 = Task.parse((uncatTaskRes.body as { task: unknown }).task);
      assert.equal(t4.project_id, null);
      assert.equal(t4.repo, null);
      assert.equal(t4.node, "local");

      const badProjectTask = await s.api.dispatch(
        req("POST", "/api/v1/tasks", { body: { goal: "不存在项目", project_id: "prj_nope" } }),
        CLIENT,
      );
      assert.equal(badProjectTask.status, 404);

      // 5) PATCH /api/v1/threads/:id rebinds and unbinds (null) project_id and emits change_log
      const unbindThread = await s.api.dispatch(
        req("PATCH", `/api/v1/threads/${thread.id}`, { body: { project_id: null } }),
        CLIENT,
      );
      assert.equal(unbindThread.status, 200);
      assert.equal(ThreadRes.parse(unbindThread.body).thread.project_id, null);

      const rebindThread = await s.api.dispatch(
        req("PATCH", `/api/v1/threads/${thread.id}`, { body: { project_id: project.id } }),
        CLIENT,
      );
      assert.equal(rebindThread.status, 200);
      assert.equal(ThreadRes.parse(rebindThread.body).thread.project_id, project.id);

      // Invalid project_id on thread create / patch returns 404
      assert.equal(
        (await s.api.dispatch(req("POST", "/api/v1/threads", { body: { title: "x", project_id: "prj_nope" } }), CLIENT)).status,
        404,
      );
      assert.equal(
        (await s.api.dispatch(req("PATCH", `/api/v1/threads/${thread.id}`, { body: { project_id: "prj_nope" } }), CLIENT)).status,
        404,
      );
    } finally {
      s.cleanup();
    }
  });

  it("enforces §读5.1 isolation: personal Projects, their threads, and their tasks never bind Feishu chats or leak to feishu:wb:*, system, work specialists, or others", async () => {
    const s = await setupEnv("prj-privacy");
    try {
      await s.local.hello();

      // 1) Creating a personal Project with feishu_chat_ids is rejected (409)
      const badCreate = await s.api.dispatch(
        req("POST", "/api/v1/projects", {
          body: { name: "个人反思记录", domain: "personal", feishu_chat_ids: ["oc_fake_grp_9"] },
        }),
        CLIENT,
      );
      assert.equal(badCreate.status, 409);

      // Create valid work & personal projects
      const workPrj = ProjectRes.parse(
        (await s.api.dispatch(
          req("POST", "/api/v1/projects", {
            body: { name: "工作项目", domain: "work", feishu_chat_ids: ["oc_fake_work_grp"] },
          }),
          CLIENT,
        )).body,
      ).project;
      const personalPrj = ProjectRes.parse(
        (await s.api.dispatch(
          req("POST", "/api/v1/projects", {
            body: { name: "私人修身计划", domain: "personal", workspace_path: "/tmp/private-notes" },
          }),
          CLIENT,
        )).body,
      ).project;

      // 2) Patching a personal Project to add feishu_chat_ids is rejected (409 + Conflict.project)
      const badPatchChats = await s.api.dispatch(
        req("PATCH", `/api/v1/projects/${personalPrj.id}`, {
          body: { feishu_chat_ids: ["oc_fake_leak_grp"] },
        }),
        CLIENT,
      );
      assert.equal(badPatchChats.status, 409);
      assert.equal(Conflict.parse(badPatchChats.body).project?.id, personalPrj.id);

      // 3) Patching a work Project with feishu_chat_ids into personal domain is rejected (409)
      const badFlipDomain = await s.api.dispatch(
        req("PATCH", `/api/v1/projects/${workPrj.id}`, { body: { domain: "personal" } }),
        CLIENT,
      );
      assert.equal(badFlipDomain.status, 409);

      // 4) Thread domain isolation:
      // Creating a work thread under a personal Project -> 409
      assert.equal(
        (await s.api.dispatch(
          req("POST", "/api/v1/threads", { body: { title: "错误域", domain: "work", project_id: personalPrj.id } }),
          CLIENT,
        )).status,
        409,
      );

      // Creating a thread under personal Project without explicit domain auto-sets domain = personal
      const pThread = ThreadRes.parse(
        (await s.api.dispatch(
          req("POST", "/api/v1/threads", { body: { title: "私人复盘对话", project_id: personalPrj.id } }),
          CLIENT,
        )).body,
      ).thread;
      assert.equal(pThread.domain, "personal");
      assert.equal(pThread.project_id, personalPrj.id);

      // Attempting to widen personal Project (which already has a personal thread) to work -> 409
      assert.equal(
        (await s.api.dispatch(req("PATCH", `/api/v1/projects/${personalPrj.id}`, { body: { domain: "work" } }), CLIENT)).status,
        409,
      );

      // Feishu workbench thread MUST NOT be bound to a personal Project (409)
      s.db.run(
        "INSERT INTO threads(id, lane, kind, domain, created_at) VALUES ('th_wb_1', 'feishu:wb:om_fake_1', 'feishu', 'work', ?)",
        Date.now(),
      );
      const wbBindPersonal = await s.api.dispatch(
        req("PATCH", "/api/v1/threads/th_wb_1", { body: { project_id: personalPrj.id } }),
        CLIENT,
      );
      assert.equal(wbBindPersonal.status, 409);

      // Moving a personal thread into a work Project -> 409
      const movePersonalToWork = await s.api.dispatch(
        req("PATCH", `/api/v1/threads/${pThread.id}`, { body: { project_id: workPrj.id } }),
        CLIENT,
      );
      assert.equal(movePersonalToWork.status, 409);

      // 5) Start a personal Project task from private client thread & a work Project task
      const privCtx = s.makeCtx("owner@client", pThread.lane, { channel: "client", surface: "client", lane: pThread.lane });
      const outPriv = await callTool(toolNamed("task_start")!, { goal: "整理个人月度复盘笔记", agent: "claude" }, privCtx);
      assert.match(outPriv, /已派发后台任务 t1/);
      await until(() => !!s.db.one("SELECT session_ref FROM tasks WHERE id = 't1'")?.session_ref);

      // Companion thread of a personal Project task MUST also have domain = 'personal'
      const threadsListRes = await s.api.dispatch(req("GET", "/api/v1/threads", { client_op_id: null }), CLIENT);
      const pTaskThread = Thread.parse(
        ((threadsListRes.body as { threads: Array<{ lane: string }> }).threads).find(
          (t) => t.lane === "task:t1",
        ),
      );
      assert.equal(pTaskThread.project_id, personalPrj.id);
      assert.equal(pTaskThread.domain, "personal");

      const workCtx = s.makeCtx("owner@client", "console:main");
      await callTool(toolNamed("task_start")!, { goal: "整理公开接口文档", project_id: workPrj.id, agent: "claude" }, workCtx);
      await until(() => !!s.db.one("SELECT session_ref FROM tasks WHERE id = 't2'")?.session_ref);

      // 6) Feishu workbench (`feishu:wb:*`) MUST refuse task_start with personal Project, and hide personal Project task in task_list & liveTasksSection
      const wbCtx = s.makeCtx("owner@feishu:workbench", "feishu:wb:oc_fake_wb_1", {
        channel: "feishu",
        surface: "feishu:workbench",
        chat: "oc_fake_wb_1",
      });
      const wbRefused = await callTool(
        toolNamed("task_start")!,
        { goal: "尝试越界绑定私人项目", project_id: personalPrj.id },
        wbCtx,
      );
      assert.match(wbRefused, /^error: .*私人项目/);

      // Work-domain specialist MUST also refuse personal Project
      const specRefused = await callTool(
        toolNamed("task_start")!,
        { goal: "工作专项越界", specialist: "work-reviewer", project_id: personalPrj.id },
        workCtx,
      );
      assert.match(specRefused, /^error: .*私人项目/);

      // task_list in private console sees both; in feishu:wb:* and system hides personal Project task t1
      const privList = await callTool(toolNamed("task_list")!, { status: "all" }, privCtx);
      assert.ok(privList.includes("整理个人月度复盘笔记") && privList.includes("整理公开接口文档"));

      const wbList = await callTool(toolNamed("task_list")!, { status: "all" }, wbCtx);
      assert.ok(wbList.includes("整理公开接口文档"), "feishu:wb sees work project task");
      assert.ok(!wbList.includes("整理个人月度复盘笔记"), "feishu:wb MUST hide personal project task");

      const sysList = await callTool(toolNamed("task_list")!, { status: "all" }, s.makeCtx("system@task", "console:main"));
      assert.ok(sysList.includes("整理公开接口文档"));
      assert.ok(!sysList.includes("整理个人月度复盘笔记"), "system col MUST hide personal project task");

      // liveTasksSection hides personal Project task on feishu:wb:* and system, returns "" for others
      assert.equal(liveTasksSection(s.db, s.nodes, "others", Date.now(), "feishu:group:oc_other"), "");
      const wbLive = liveTasksSection(s.db, s.nodes, "typed", Date.now(), "feishu:wb:oc_fake_wb_1");
      assert.ok(wbLive.includes("整理公开接口文档"));
      assert.ok(!wbLive.includes("整理个人月度复盘笔记"), "liveTasksSection on feishu:wb:* MUST hide personal project task");

      const consoleLive = liveTasksSection(s.db, s.nodes, "typed", Date.now(), "console:main");
      assert.ok(consoleLive.includes("整理个人月度复盘笔记") && consoleLive.includes("整理公开接口文档"));

      // 7) Lane-scoped project query & Feishu chat lookup helpers strictly isolate personal Projects
      assert.equal(listProjectsForLane(s.db, "others", "feishu:group:oc_other").length, 0);
      assert.deepEqual(
        listProjectsForLane(s.db, "typed", "feishu:wb:oc_fake_wb_1").map((p) => p.id),
        [workPrj.id],
      );
      assert.deepEqual(
        listProjectsForLane(s.db, "typed", "console:main").map((p) => p.id).sort(),
        [workPrj.id, personalPrj.id].sort(),
      );
      assert.equal(findProjectByFeishuChatId(s.db, "oc_fake_work_grp")?.id, workPrj.id);

      // Even if a rogue DB row had feishu_chat_ids on a personal project, findProjectByFeishuChatId MUST never match it
      s.db.run(
        "UPDATE projects SET feishu_chat_ids_json = ? WHERE id = ?",
        JSON.stringify(["oc_rogue_personal_chat"]),
        personalPrj.id,
      );
      assert.equal(findProjectByFeishuChatId(s.db, "oc_rogue_personal_chat"), undefined);
    } finally {
      s.cleanup();
    }
  });
});
