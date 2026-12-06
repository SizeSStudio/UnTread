// Wave 2: Task DAG & Hierarchy tests — pure TaskGraph (cycles, parent-child inheritance,
// require_done vs in_review, brokenByCancelled, chainedBaseBranch, topologicalLevels & critical path)
// and TaskEngine integration (queued waiting_deps -> auto-unblock, patchTask review/comment/wake_worker,
// cancel broken-edge notification, Room ↔ Task injection, and sibling completion coalescing).
// All data is fictional.
import { test } from "node:test";
import assert from "node:assert/strict";
import type { Req, Res } from "../../protocol/frames.ts";
import type { Hello } from "../../protocol/node/hello.ts";
import { PROTOCOL } from "../../protocol/version.ts";
import { ambientHome } from "./helpers.ts";
import { createApi, type DispatchCaller } from "../src/api/index.ts";
import { authorize } from "../src/link/roles.ts";
import { loadAll, useConfigDir } from "../src/config/load.ts";
import { refreshKnown } from "../src/tools/redact.ts";
import { setAdminSink } from "../src/notify.ts";
import type { NodePeer } from "../src/link/session.ts";
import { NodeRegistry } from "../src/tasks/nodes.ts";
import { TaskEngine, TaskError } from "../src/tasks/engine.ts";
import { nodeRoutes } from "../src/tasks/node-api.ts";
import { nodeTools } from "../src/tasks/tools.ts";
import { TaskGraph, topologicalLevels, type GraphEdge, type GraphTask } from "../src/tasks/graph.ts";
import { RoomService } from "../src/rooms/service.ts";

class FakeNode implements NodePeer {
  readonly id: string;
  readonly got: { method: string; path: string; body: any }[] = [];
  #api: ReturnType<typeof createApi>;
  #n = 1;
  #seq = new Map<string, number>();

  constructor(id: string, api: ReturnType<typeof createApi>) {
    this.id = id;
    this.#api = api;
  }

  async request(method: Req["method"], path: string, body: unknown): Promise<Res> {
    this.got.push({ method, path, body });
    const b = body as any;
    if (method === "POST" && path === "/node/v1/sessions") {
      return {
        t: "res",
        id: 0,
        status: 200,
        body: {
          session_ref: b.resume_ref ?? `s-${b.task_id}-${b.attempt}`,
          workdir: b.worktree ? `${b.cwd}/.sbot-wt/${b.task_id}` : b.cwd,
          ...(b.worktree
            ? { worktree: { path: `${b.cwd}/.sbot-wt/${b.task_id}`, repo: b.worktree.repo, branch: b.worktree.branch } }
            : {}),
        },
      } as Res;
    }
    if (/\/steer$/.test(path)) return { t: "res", id: 0, status: 200, body: { applied: true } } as Res;
    if (/\/turns$/.test(path) || /\/interrupt$/.test(path)) return { t: "res", id: 0, status: 200, body: {} } as Res;
    if (method === "DELETE") return { t: "res", id: 0, status: 200, body: { released: true } } as Res;
    return { t: "res", id: 0, status: 404, body: { error: "no route" } } as Res;
  }

  caller(): DispatchCaller {
    return { device_id: this.id, role: "node", peer: this };
  }

  post(path: string, body: unknown) {
    return this.#api.dispatch({ t: "req", id: this.#n++, method: "POST", path, body } as Req, this.caller());
  }

  hello() {
    return this.post("/node/v1/hello", {
      version: PROTOCOL.current,
      sha: "nodesha0000",
      os: "linux",
      agents: [{ kind: "claude", version: "0.0.1" }],
      capabilities: { claude: { steer: true, resume: true, permissions: true, ask: true } },
      quotas: {},
      cwd: "/tmp/demo-ws",
      app_version: "0.4.0",
      sessions: [],
    } satisfies Partial<Hello>);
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

async function until(fn: () => boolean, ms = 3000, label = "condition") {
  const end = Date.now() + ms;
  while (!fn()) {
    if (Date.now() > end) throw new Error(`timed out waiting for ${label}`);
    await new Promise((r) => setTimeout(r, 10));
  }
}

async function setupEngine(extraDeps: { rooms?: RoomService; coalesceWindowMs?: number } = {}) {
  const { h, db } = await ambientHome("task-graph", { "people.yaml": "owner:\n  name: 小测\n" });
  useConfigDir(h.config);
  loadAll();
  refreshKnown();
  setAdminSink(() => {});
  const nodes = new NodeRegistry({ db, hubSha: () => "hubsha1111", tools: nodeTools });
  const engine = new TaskEngine({
    db,
    h,
    nodes,
    ...(extraDeps.rooms ? { rooms: extraDeps.rooms } : {}),
    ...(extraDeps.coalesceWindowMs !== undefined ? { coalesceWindowMs: extraDeps.coalesceWindowMs } : {}),
  });
  const api = createApi({
    db,
    blobs: h.blobs,
    hubSha: () => "hubsha1111",
    authorize,
    tasks: engine,
    node: nodeRoutes({ blobs: h.blobs, nodes, engine }),
  });
  const node = new FakeNode("local", api);
  await node.hello();
  return { h, db, nodes, engine, api, node };
}

test("TaskGraph (pure): readiness rules (require_done vs in_review), parent-child inheritance, and cycle detection", () => {
  const tasks: GraphTask[] = [
    { id: "t1", status: "done", review_state: "in_review", parent_id: null, repo: "/repo/a", worktree_branch: "sbot/t1" },
    { id: "t2", status: "queued", review_state: null, parent_id: null, repo: "/repo/a" },
    { id: "t3", status: "queued", review_state: null, parent_id: null, repo: "/repo/a" },
    { id: "t4", status: "queued", review_state: null, parent_id: "t3", repo: "/repo/a" }, // child inherits t3's dep!
    { id: "t5", status: "running", review_state: null, parent_id: null, repo: "/repo/b" },
  ];
  const edges: GraphEdge[] = [
    { task_id: "t2", depends_on_id: "t1", require_done: false }, // satisfied by in_review!
    { task_id: "t3", depends_on_id: "t1", require_done: true },  // waits for done (approved/not in_review)!
  ];
  const g = new TaskGraph(tasks, edges);

  // require_done = false unlocks on in_review; require_done = true stays waiting
  assert.equal(g.isReady("t2"), true);
  assert.equal(g.isReady("t3"), false);
  // Child t4 inherits parent t3's dependency on t1!
  assert.equal(g.isReady("t4"), false);
  assert.deepEqual(g.heldBy("t4").map((e) => [e.depends_on_id, e.inherited]), [["t1", true]]);

  // Chained base_branch: t2 has 1 same-repo unfinished (in_review) worktree dep t1 -> suggests sbot/t1!
  assert.deepEqual(g.chainedBaseBranch("t2"), { kind: "branch", task_id: "t1", branch: "sbot/t1" });
  // Parent t3 has children -> no worktree base branch
  assert.deepEqual(g.chainedBaseBranch("t3"), { kind: "none" });

  // Once t1 is fully approved/done, t3 & t4 become ready and chainedBaseBranch returns kind="head"
  const gDone = new TaskGraph(
    tasks.map((t) => (t.id === "t1" ? { ...t, status: "done", review_state: "approved" } : t)),
    edges,
  );
  assert.equal(gDone.isReady("t3"), true);
  assert.equal(gDone.isReady("t4"), true);
  assert.deepEqual(gDone.chainedBaseBranch("t2"), { kind: "head", task_id: "t1" });

  // Direct cycle detection
  assert.throws(() => g.checkEdge("t1", "t1"), /不能依赖自己/);
  assert.throws(() => g.checkEdge("t1", "t2"), /循环依赖/);
  // Tree-inherited cycles: t1 cannot wait for t4 (t4 is child of t3 which waits on t1)
  assert.throws(() => g.checkEdge("t1", "t4"), /循环依赖/);
  // Child cannot wait for parent; parent cannot wait for child
  assert.throws(() => g.checkEdge("t4", "t3"), /父任务/);
  assert.throws(() => g.checkEdge("t3", "t4"), /子任务/);
  // Reparenting closing a cycle: making t1 a child of t2 (which waits on t1) must throw!
  assert.throws(() => g.checkParent("t1", "t2"), /循环依赖/);
});

test("TaskGraph (pure): brokenByCancelled and topologicalLevels + criticalPath", () => {
  const tasks: GraphTask[] = [
    { id: "t1", status: "cancelled", parent_id: null },
    { id: "t2", status: "queued", parent_id: null },
    { id: "t3", status: "queued", parent_id: "t2" },
    { id: "t4", status: "done", parent_id: null },
    { id: "t5", status: "queued", parent_id: null },
    { id: "t6", status: "queued", parent_id: null },
  ];
  const edges: GraphEdge[] = [
    { task_id: "t2", depends_on_id: "t1", require_done: true },
    { task_id: "t5", depends_on_id: "t4", require_done: true },
    { task_id: "t6", depends_on_id: "t5", require_done: true },
    { task_id: "t6", depends_on_id: "t2", require_done: false },
  ];
  const g = new TaskGraph(tasks, edges);

  // Cancelling t1 breaks both direct dependent t2 AND inherited subtask t3
  assert.deepEqual(g.brokenByCancelled("t1").map((t) => t.id), ["t2", "t3"]);
  assert.equal(g.gate("t2").state, "broken");
  assert.equal(g.gate("t3").state, "broken");

  // Topological levels & critical path on a clean diamond + deep chain
  const dagTasks: GraphTask[] = [
    { id: "t1", status: "done", parent_id: null },
    { id: "t2", status: "queued", parent_id: null },
    { id: "t3", status: "queued", parent_id: null },
    { id: "t4", status: "queued", parent_id: null },
    { id: "t5", status: "queued", parent_id: null },
  ];
  const dagEdges: GraphEdge[] = [
    { task_id: "t2", depends_on_id: "t1", require_done: true },
    { task_id: "t3", depends_on_id: "t1", require_done: true },
    { task_id: "t4", depends_on_id: "t2", require_done: true },
    { task_id: "t5", depends_on_id: "t4", require_done: true },
    { task_id: "t5", depends_on_id: "t3", require_done: true },
  ];
  const topo = topologicalLevels(dagTasks, dagEdges);
  assert.deepEqual(topo.columns, [["t1"], ["t2", "t3"], ["t4"], ["t5"]]);
  assert.deepEqual(topo.criticalPath, ["t1", "t2", "t4", "t5"]);
  assert.equal(topo.levels.get("t5"), 3);
});

test("TaskEngine DAG: queued dependency blocks session open, unblocks on in_review/done, chains base_branch, rejects cycles", async () => {
  const s = await setupEngine();
  try {
    // Start upstream task t1 with a worktree
    const t1 = s.engine.start({ goal: "实现底层 Schema", repo: "/tmp/repo-dag" });
    await until(() => !!s.db.one("SELECT session_ref FROM tasks WHERE id = 't1'")?.session_ref, 3000, "t1 session");
    // Simulate t1 having an active worktree branch
    s.db.run(
      "INSERT INTO worktrees(node, path, task_id, repo, branch, state, created_at) VALUES ('local', '/tmp/repo-dag/.wt/t1', 't1', '/tmp/repo-dag', 'sbot/t1', 'in_use', ?)",
      Date.now(),
    );

    const t1Id = String(t1.id);
    // Start downstream task t2 with require_done: false (unlocks on in_review)
    const t2 = s.engine.start({
      goal: "编写上层 API",
      repo: "/tmp/repo-dag",
      depends_on: [{ task_id: t1Id, require_done: false }],
    });
    const t2Id = String(t2.id);
    // Start downstream task t3 with require_done: true (must wait until approved/done)
    const t3 = s.engine.start({
      goal: "集成发布验收",
      repo: "/tmp/repo-dag",
      depends_on: [{ task_id: t1Id, require_done: true }],
    });
    const t3Id = String(t3.id);

    await new Promise((r) => setTimeout(r, 40));
    assert.equal(s.db.one<any>("SELECT status, attempt, session_ref FROM tasks WHERE id = ?", t2Id)!.attempt, 0);
    assert.equal(s.db.one<any>("SELECT status, attempt, session_ref FROM tasks WHERE id = ?", t3Id)!.attempt, 0);
    assert.ok(s.db.kvGet(`task.waiting_deps:${t2Id}`), "waiting_deps metadata must be recorded");

    // Cycle validation on patchTask: t1 depending on t2 must fail with 400
    await assert.rejects(
      () => s.engine.patchTask(t1Id, { depends_on: [{ task_id: t2Id, require_done: true }] }),
      (err: unknown) => err instanceof TaskError && err.status === 400,
    );

    // Mark t1 as in_review (still awaiting review) -> t2 MUST unblock and inherit base_branch `sbot/t1`, while t3 stays queued!
    await s.engine.patchTask(t1Id, { review_state: "in_review" });
    await until(() => !!s.db.one("SELECT session_ref FROM tasks WHERE id = ?", t2Id)?.session_ref, 3000, "t2 unblocked");

    const t2Row = s.db.one<any>("SELECT * FROM tasks WHERE id = ?", t2Id)!;
    assert.equal(t2Row.base_branch, "sbot/t1", "chainedBaseBranch must persist upstream worktree branch");
    const t2OpenReq = s.node.got.find((g) => g.path === "/node/v1/sessions" && g.body.task_id === t2Id);
    assert.match(String(t2OpenReq?.body.prompt ?? ""), /\[Base Branch: sbot\/t1\]/);
    assert.equal(s.db.one<any>("SELECT attempt FROM tasks WHERE id = ?", t3Id)!.attempt, 0, "t3 (require_done=true) must still wait");

    // Finish t1 and approve -> t3 MUST now unblock automatically!
    await s.node.events(t1Id, 1, [{ k: "turn_end", stop: "done" }]);
    await s.engine.patchTask(t1Id, { review_state: "approved" });
    await until(() => !!s.db.one("SELECT session_ref FROM tasks WHERE id = ?", t3Id)?.session_ref, 3000, "t3 unblocked");
    assert.equal(s.db.one<any>("SELECT status FROM tasks WHERE id = ?", t3Id)!.status, "running");
  } finally {
    s.engine.stopLoop();
    s.db.close();
  }
});

test("TaskEngine patchTask (wake_worker default false vs rework true), cancel broken-edge notice, Room bridge & sibling coalescing", async () => {
  const { db, h, nodes } = await (async () => {
    const base = await setupEngine();
    base.engine.stopLoop();
    return { db: base.db, h: base.h, nodes: base.nodes };
  })();

  const roomWakes: string[] = [];
  const rooms = new RoomService({
    db,
    onWakeParticipant: async (ctx) => {
      roomWakes.push(`${ctx.participant.agent_id}:${ctx.trigger.task_id}`);
      return "房间收到";
    },
  });
  const room = rooms.createRoom({
    title: "DAG 联调作战室",
    goal: "测试任务回告",
    steward_id: "main",
    participants: [{ agent_id: "main", kind: "main", label: "主助手" }],
  });
  rooms.recordDecision(room.id, { author_id: "main" }, "采用最小侵入方案");

  const engine = new TaskEngine({ db, h, nodes, rooms, coalesceWindowMs: 40 });
  const api = createApi({
    db,
    blobs: h.blobs,
    hubSha: () => "hubsha1111",
    authorize,
    tasks: engine,
    node: nodeRoutes({ blobs: h.blobs, nodes, engine }),
  });
  const node = new FakeNode("local", api);
  await node.hello();

  try {
    // 1. Room-bound task gets read-only room context injected on open & posts completion update back to room!
    const parent = engine.start({ goal: "父阶段任务", room_id: room.id, origin_lane: "console:main" });
    const parentId = String(parent.id);
    await until(() => !!db.one("SELECT session_ref FROM tasks WHERE id = ?", parentId)?.session_ref);
    const openParent = node.got.find((g) => g.path === "/node/v1/sessions" && g.body.task_id === parentId);
    assert.match(String(openParent?.body.prompt ?? ""), /采用最小侵入方案/);

    // 2. patchTask with plain review comment: default wake_worker = false (does NOT steer worker!)
    const steersBefore = node.got.filter((g) => /\/steer$/.test(g.path)).length;
    await engine.patchTask(parentId, { comment: "先记一条复查笔记" });
    const steersAfterNote = node.got.filter((g) => /\/steer$/.test(g.path)).length;
    assert.equal(steersAfterNote, steersBefore, "plain review comment must NOT wake worker by default");
    const commentItem = db.one<any>("SELECT * FROM run_items WHERE lane = ? AND name = 'review_comment'", `task:${parentId}`);
    assert.ok(commentItem, "review comment must still be persisted on task timeline");

    // 3. patchTask with review_state='changes_requested': default wake_worker = true (steers worker!)
    await engine.patchTask(parentId, { review_state: "changes_requested", comment: "请补齐错误分支单测" });
    const steersAfterRework = node.got.filter((g) => /\/steer$/.test(g.path)).length;
    assert.equal(steersAfterRework, steersBefore + 1, "changes_requested must wake worker by default");

    // Finish parent -> room receives task_card & wakes steward!
    await node.events(parentId, 1, [
      { k: "message", item: "m_p", text: "父任务已完成" },
      { k: "turn_end", stop: "done" },
    ]);
    await until(() => roomWakes.length >= 1, 3000, "room task update wake");
    await rooms.idle();
    assert.equal(db.one<any>("SELECT review_state FROM tasks WHERE id = ?", parentId)!.review_state, "in_review");
    engine.flushCoalesced();

    // 4. Sibling completion coalescing: two subtasks sharing parent_id & origin_lane finish together -> 1 merged inbox row!
    const s1 = engine.start({ goal: "子任务 A", parent_id: parentId, origin_lane: "console:t:coalesce" });
    const s2 = engine.start({ goal: "子任务 B", parent_id: parentId, origin_lane: "console:t:coalesce" });
    const s1Id = String(s1.id);
    const s2Id = String(s2.id);
    await until(() => !!db.one("SELECT session_ref FROM tasks WHERE id = ?", s1Id)?.session_ref);
    await until(() => !!db.one("SELECT session_ref FROM tasks WHERE id = ?", s2Id)?.session_ref);

    await node.events(s1Id, 1, [{ k: "message", item: "ms1", text: "A 搞定" }, { k: "turn_end", stop: "done" }]);
    await node.events(s2Id, 1, [{ k: "message", item: "ms2", text: "B 搞定" }, { k: "turn_end", stop: "done" }]);

    // Wait for coalesce window (40ms)
    await until(
      () => db.all("SELECT * FROM inbox WHERE lane = 'console:t:coalesce' AND source = 'task_done'").length === 1,
      2000,
      "coalesced inbox row",
    );
    const inboxRows = db.all<any>("SELECT * FROM inbox WHERE lane = 'console:t:coalesce' AND source = 'task_done'");
    assert.equal(inboxRows.length, 1, "rapid sibling completions must coalesce into a single wake-up");
    const payload = JSON.parse(String(inboxRows[0]!.payload_json));
    assert.equal(payload.coalesced, true);
    assert.match(String(payload.text), new RegExp(s1Id));
    assert.match(String(payload.text), new RegExp(s2Id));

    // 5. Cancel upstream notifies broken downstream dependent without auto-cancelling it!
    const up = engine.start({ goal: "待取消上游" });
    const upId = String(up.id);
    await until(() => !!db.one("SELECT session_ref FROM tasks WHERE id = ?", upId)?.session_ref);
    const down = engine.start({
      goal: "等待上游的下游任务",
      room_id: room.id,
      depends_on: [{ task_id: upId, require_done: true }],
    });
    const downId = String(down.id);
    await engine.cancel(upId);
    await rooms.idle();

    const downRow = db.one<any>("SELECT status FROM tasks WHERE id = ?", downId)!;
    assert.equal(downRow.status, "queued", "downstream task must stay queued for user decision, not auto-cancelled");
    assert.deepEqual(JSON.parse(db.kvGet(`task.broken_deps:${downId}`) ?? "[]"), [upId]);
    const notice = db.one<any>("SELECT * FROM run_items WHERE lane = ? AND kind = 'notice'", `task:${downId}`);
    assert.ok(notice && String(notice.body_json).includes(upId));
  } finally {
    engine.stopLoop();
    db.close();
  }
});

test("#249 TaskGraph (pure): all-cancelled parent -> cancelled, failed upstream -> broken, nonexistent taskId & dangling edges fail closed", () => {
  // 1. Parent whose children are ALL cancelled must have effective state "cancelled" (not "waiting"),
  //    breaking downstream dependents via gate() and brokenByCancelled().
  const tasks: GraphTask[] = [
    { id: "p1", status: "queued", parent_id: null },
    { id: "c1", status: "cancelled", parent_id: "p1" },
    { id: "c2", status: "cancelled", parent_id: "p1" },
    { id: "d1", status: "queued", parent_id: null },
    { id: "d1_sub", status: "queued", parent_id: "d1" },
    // Upstream failed leaf & parent with a failed child
    { id: "f_leaf", status: "failed", parent_id: null },
    { id: "d_fail", status: "queued", parent_id: null },
    { id: "p_fail", status: "queued", parent_id: null },
    { id: "pf_c1", status: "failed", parent_id: "p_fail" },
    { id: "pf_c2", status: "done", parent_id: "p_fail" },
    { id: "d_pfail", status: "queued", parent_id: null },
    // Dangling dependency edge target (missing from tasks list)
    { id: "d_dangle", status: "queued", parent_id: null },
    { id: "d_dangle_child", status: "queued", parent_id: "d_dangle" },
  ];
  const edges: GraphEdge[] = [
    { task_id: "d1", depends_on_id: "p1", require_done: true },
    { task_id: "d_fail", depends_on_id: "f_leaf", require_done: false },
    { task_id: "d_pfail", depends_on_id: "p_fail", require_done: true },
    { task_id: "d_dangle", depends_on_id: "t_missing_999", require_done: true },
  ];
  const g = new TaskGraph(tasks, edges);

  // All-cancelled parent
  assert.equal(g.stateOf({ depends_on_id: "p1", require_done: true }), "cancelled");
  assert.equal(g.isReady("d1"), false);
  const d1Gate = g.gate("d1");
  assert.equal(d1Gate.state, "broken");
  if (d1Gate.state === "broken") {
    assert.deepEqual(d1Gate.cancelled.map((t) => t.id), ["p1"]);
  }
  assert.deepEqual(
    g.brokenByCancelled("c2").map((t) => t.id).sort(),
    ["d1", "d1_sub"],
    "cancelling last live subtask must report downstream dependents of parent as broken",
  );
  // Adding a brand-new edge targeting an effectively-cancelled parent must be rejected
  assert.throws(() => g.checkEdge("d_fail", "p1"), /已取消/);

  // Failed upstream (leaf & parent)
  assert.equal(g.stateOf({ depends_on_id: "f_leaf", require_done: false }), "failed");
  assert.equal(g.isReady("d_fail"), false);
  const failGate = g.gate("d_fail");
  assert.equal(failGate.state, "broken");
  if (failGate.state === "broken") {
    assert.deepEqual(failGate.failed.map((t) => t.id), ["f_leaf"]);
  }
  assert.deepEqual(g.brokenByFailed("f_leaf").map((t) => t.id), ["d_fail"]);

  assert.equal(g.stateOf({ depends_on_id: "p_fail", require_done: true }), "failed");
  assert.equal(g.isReady("d_pfail"), false);
  assert.deepEqual(g.brokenByFailed("pf_c1").map((t) => t.id), ["d_pfail"]);

  // Nonexistent task ID must NEVER be vacuously ready
  assert.equal(g.isReady("t_nonexistent"), false);
  const missingGate = g.gate("t_nonexistent");
  assert.equal(missingGate.state, "broken");
  if (missingGate.state === "broken") {
    assert.deepEqual(missingGate.missing, ["t_nonexistent"]);
  }

  // Dangling edge to missing upstream must NOT be silently dropped (fails closed for task & child)
  assert.equal(g.isReady("d_dangle"), false);
  assert.equal(g.isReady("d_dangle_child"), false);
  const dangleGate = g.gate("d_dangle");
  assert.equal(dangleGate.state, "broken");
  if (dangleGate.state === "broken") {
    assert.deepEqual(dangleGate.missing, ["t_missing_999"]);
  }
});

test("#249 TaskEngine DAG: upstream failure and all-cancelled parent subtasks notify downstream dependents; removing dep unblocks", async () => {
  const s = await setupEngine();
  try {
    // 1. Upstream task fails via turn_end: error -> downstream dependent is notified instead of silently stalling
    const up = s.engine.start({ goal: "会失败的上游任务" });
    const upId = String(up.id);
    await until(() => !!s.db.one("SELECT session_ref FROM tasks WHERE id = ?", upId)?.session_ref, 3000, "up session");

    const downFail = s.engine.start({
      goal: "依赖失败上游的下游",
      depends_on: [{ task_id: upId, require_done: true }],
    });
    const downFailId = String(downFail.id);

    await s.node.events(upId, 1, [{ k: "turn_end", stop: "error", error: "build failed" }]);
    await until(() => !!s.db.kvGet(`task.broken_deps:${downFailId}`), 3000, "downFail broken_deps notice");

    assert.deepEqual(JSON.parse(s.db.kvGet(`task.broken_deps:${downFailId}`) ?? "[]"), [upId]);
    const failNotice = s.db.one<any>("SELECT body_json FROM run_items WHERE lane = ? AND kind = 'notice'", `task:${downFailId}`);
    assert.ok(failNotice && String(failNotice.body_json).includes(upId) && String(failNotice.body_json).includes("失败"));
    const failTrace = s.db.one<any>("SELECT * FROM action_traces WHERE trace_id = ? AND stage = 'broken_dep'", `task:${downFailId}`);
    assert.ok(failTrace, "failed upstream must record a broken_dep trace on downstream");

    // Removing the broken dependency via patchTask automatically unblocks and starts downstream!
    await s.engine.patchTask(downFailId, { depends_on: [] });
    await until(() => !!s.db.one("SELECT session_ref FROM tasks WHERE id = ?", downFailId)?.session_ref, 3000, "downFail unblocked after dep removal");
    assert.equal(s.db.kvGet(`task.broken_deps:${downFailId}`), undefined);

    // 2. Parent with 2 subtasks: cancelling the last live subtask notifies downstream depending on the parent
    const parent = s.engine.start({ goal: "父任务容器" });
    const parentId = String(parent.id);
    await until(() => !!s.db.one("SELECT session_ref FROM tasks WHERE id = ?", parentId)?.session_ref, 3000, "parent session");

    const sub1 = s.engine.start({ goal: "子任务 1", parent_id: parentId });
    const sub2 = s.engine.start({ goal: "子任务 2", parent_id: parentId });
    const sub1Id = String(sub1.id);
    const sub2Id = String(sub2.id);
    await until(() => !!s.db.one("SELECT session_ref FROM tasks WHERE id = ?", sub1Id)?.session_ref);
    await until(() => !!s.db.one("SELECT session_ref FROM tasks WHERE id = ?", sub2Id)?.session_ref);

    const downParent = s.engine.start({
      goal: "等待父任务的下游",
      depends_on: [{ task_id: parentId, require_done: true }],
    });
    const downParentId = String(downParent.id);

    // Cancelling only sub1 leaves sub2 live -> downstream NOT broken yet
    await s.engine.cancel(sub1Id);
    assert.equal(s.db.kvGet(`task.broken_deps:${downParentId}`), undefined, "1 of 2 subtasks cancelled must not break downstream");

    // Cancelling sub2 makes ALL subtasks cancelled -> parent effectively cancelled -> downstream notified!
    await s.engine.cancel(sub2Id);
    assert.deepEqual(JSON.parse(s.db.kvGet(`task.broken_deps:${downParentId}`) ?? "[]"), [parentId]);
    const parentNotice = s.db.one<any>("SELECT body_json FROM run_items WHERE lane = ? AND kind = 'notice'", `task:${downParentId}`);
    assert.ok(parentNotice && String(parentNotice.body_json).includes(parentId) && String(parentNotice.body_json).includes(sub2Id));
  } finally {
    s.engine.stopLoop();
    s.db.close();
  }
});

