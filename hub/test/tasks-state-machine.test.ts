// TLA+ Batch A (Issue #178) state-machine race regression tests for the hub task engine.
// Each test reproduces the exact minimal counterexample trace discovered by TLC for BUG-01..06
// and asserts that the safety invariants hold after the fix. All data is fictional.
import { test } from "node:test";
import assert from "node:assert/strict";
import type { Req, Res } from "../../protocol/frames.ts";
import type { Hello } from "../../protocol/node/hello.ts";
import { PROTOCOL } from "../../protocol/version.ts";
import { ambientHome } from "./helpers.ts";
import { createApi, type DispatchCaller } from "../src/api/index.ts";
import { authorize } from "../src/link/roles.ts";
import { NodeOffline, NodeRegistry } from "../src/tasks/nodes.ts";
import { TaskEngine, TaskError } from "../src/tasks/engine.ts";
import { nodeRoutes } from "../src/tasks/node-api.ts";
import { nodeTools } from "../src/tasks/tools.ts";
import { decide } from "../src/approvals.ts";
import { allTools } from "../src/tools/registry.ts";
import { registerBuiltinTools as registerTools } from "../src/tools/builtin.ts";
import { Scheduler } from "../src/timers/schedule.ts";
import { setAdminSink } from "../src/notify.ts";
import { loadAll, useConfigDir } from "../src/config/load.ts";
import { refreshKnown } from "../src/tools/redact.ts";
import type { NodePeer } from "../src/link/session.ts";

interface Deferred<T> {
  promise: Promise<T>;
  resolve: (v: T) => void;
  reject: (e: unknown) => void;
}

function deferred<T>(): Deferred<T> {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

type AsyncHandler = (
  body: Record<string, any>,
  path: string,
) => Promise<{ status: number; body?: unknown }> | { status: number; body?: unknown };

class AsyncFakeNode implements NodePeer {
  readonly id: string;
  readonly got: { method: string; path: string; body: any }[] = [];
  on: Record<string, AsyncHandler> = {};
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
          workdir: b.worktree ? `${b.cwd}/.ut-wt/${b.task_id}` : b.cwd,
          ...(b.worktree
            ? { worktree: { path: `${b.cwd}/.ut-wt/${b.task_id}`, repo: b.worktree.repo, branch: b.worktree.branch } }
            : {}),
        },
      }),
      "POST turns": () => ({ status: 200, body: {} }),
      "POST steer": () => ({ status: 200, body: { applied: true } }),
      "POST interrupt": () => ({ status: 200, body: {} }),
      "POST permission": () => ({ status: 200, body: { ok: true } }),
      "DELETE session": () => ({ status: 200, body: { released: true } }),
      "POST /node/v1/worktrees/cleanup": () => ({ status: 200, body: { removed: true } }),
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
    const r = h ? await h((body ?? {}) as Record<string, any>, path) : { status: 404, body: { error: "fake: no route" } };
    return { t: "res", id: 0, status: r.status, ...(r.body === undefined ? {} : { body: r.body }) } as Res;
  }

  caller(): DispatchCaller {
    return { device_id: this.id, role: "node", peer: this };
  }

  post(path: string, body: unknown, method: Req["method"] = "POST") {
    return this.#api.dispatch({ t: "req", id: this.#n++, method, path, body } as Req, this.caller());
  }

  hello(extra: Partial<Hello> = {}) {
    return this.post("/node/v1/hello", {
      version: PROTOCOL.current,
      sha: "nodesha0000",
      os: "linux",
      agents: [{ kind: "claude", version: "0.0.1" }],
      capabilities: { claude: { steer: true, resume: true, permissions: true, ask: true } },
      quotas: {},
      cwd: "/home/demo",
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

  sent(re: RegExp) {
    return this.got.filter((g) => re.test(`${g.method} ${g.path}`));
  }
}

async function until(f: () => boolean, ms = 3000) {
  const end = Date.now() + ms;
  while (!f()) {
    if (Date.now() > end) throw new Error("timed out waiting for condition");
    await new Promise((r) => setTimeout(r, 10));
  }
}

async function setup() {
  const { h, db } = await ambientHome("tasks-sm", {
    "people.yaml": "owner:\n  name: 小测\n  ids:\n    github: demo-owner\n",
  });
  useConfigDir(h.config);
  loadAll();
  refreshKnown();
  if (!allTools().length) registerTools();
  setAdminSink(() => {});
  const nodes = new NodeRegistry({ db, hubSha: () => "hubsha1111", tools: nodeTools });
  const engine = new TaskEngine({ db, h, nodes });
  const api = createApi({
    db,
    blobs: h.blobs,
    hubSha: () => "hubsha1111",
    authorize,
    tasks: engine,
    node: nodeRoutes({ blobs: h.blobs, nodes, engine }),
  });
  const fake = new AsyncFakeNode("local", api);
  const task = (id: string) => db.one<Record<string, any>>("SELECT * FROM tasks WHERE id = ?", id)!;
  const started = async (goal = "示例任务", extra: Record<string, unknown> = {}) => {
    const t = engine.start({ goal, ...extra });
    await until(() => !!task(String(t.id)).session_ref);
    return String(t.id);
  };
  const fireTimers = async () => {
    db.run("UPDATE timers SET due_at = ? WHERE status = 'pending' AND kind = 'task'", Date.now() - 1);
    new Scheduler().tick();
    await engine.idle();
  };
  return { h, db, nodes, engine, api, fake, task, started, fireTimers };
}

// ── BUG-01: StartOpenSession -> CancelTask -> FinishOpenSessionOk ──────────────────────────────────────────────

test("BUG-01: cancel while openTaskSession is in flight keeps cancelled, releases session, marks worktree kept, and interrupts+deletes on node", async () => {
  const s = await setup();
  await s.fake.hello();
  // First task occupies /home/demo/repo so second task requests a worktree
  await s.started("任务一", { repo: "/home/demo/repo" });

  const openGate = deferred<{ status: number; body?: unknown }>();
  let openReqBody: Record<string, any> | undefined;
  s.fake.on["POST /node/v1/sessions"] = (b) => {
    openReqBody = b;
    return openGate.promise;
  };

  // StartOpenSession
  const t2 = s.engine.start({ goal: "任务二", repo: "/home/demo/repo" });
  const id = String(t2.id);
  await until(() => openReqBody !== undefined);
  assert.equal(s.task(id).status, "running");
  assert.equal(s.task(id).session_ref, null);

  // CancelTask while POST /node/v1/sessions is still in flight
  await s.engine.cancel(id);
  assert.equal(s.task(id).status, "cancelled");

  // FinishOpenSessionOk
  const wtPath = `/home/demo/repo/.ut-wt/${id}`;
  openGate.resolve({
    status: 200,
    body: {
      session_ref: `s-${id}-1`,
      workdir: wtPath,
      worktree: { path: wtPath, repo: "/home/demo/repo", branch: `sbot/${id}` },
    },
  });

  // Wait for best-effort interrupt + DELETE to hit the node
  await until(() => s.fake.sent(new RegExp(`DELETE /node/v1/sessions/s-${id}-1$`)).length === 1);

  assert.equal(s.task(id).status, "cancelled", "cancelled status must not be overwritten");
  assert.equal(s.task(id).session_ref, `s-${id}-1`, "session_ref recorded for traceability");

  const sess = s.db.one<any>("SELECT * FROM task_sessions WHERE task_id = ? AND session_ref = ?", id, `s-${id}-1`)!;
  assert.equal(sess.proc, "released", "session proc must be released, not live");
  assert.ok(sess.released_at != null);

  const wt = s.db.one<any>("SELECT * FROM worktrees WHERE node = 'local' AND path = ?", wtPath)!;
  assert.equal(wt.state, "kept", "worktree must be kept, never stuck in_use");

  const run = s.db.one<any>("SELECT * FROM runs WHERE task_id = ?", id)!;
  assert.notEqual(run.status, "running", "runs row must not remain running");
  assert.equal(run.status, "aborted");

  assert.equal(s.fake.sent(new RegExp(`POST /node/v1/sessions/s-${id}-1/interrupt$`)).length, 1);
  assert.equal(s.fake.sent(new RegExp(`DELETE /node/v1/sessions/s-${id}-1$`)).length, 1);

  // Worktree marked 'kept' must be cleanable by user action
  const cleaned = await s.engine.cleanupWorktree("local", wtPath, "device:cli");
  assert.equal(cleaned.state, "deleted");
});

// ── BUG-02: StartNormalTurn -> CancelTask -> FinishTurnFail ───────────────────────────────────────────────────

test("BUG-02: sendTaskTurn rollback never resurrects cancelled or done tasks (non-offline 500 & NodeOffline)", async () => {
  const s = await setup();
  await s.fake.hello();

  // Subcase A: non-offline 500 after CancelTask
  const idA = await s.started("任务 A");
  await s.fake.events(idA, 1, [{ k: "turn_end", stop: "done" }]);
  assert.equal(s.task(idA).status, "done");

  const turnGateA = deferred<{ status: number; body?: unknown }>();
  let turnStartedA = false;
  s.fake.on["POST turns"] = () => {
    turnStartedA = true;
    return turnGateA.promise;
  };

  await s.engine.steer(idA, "第二轮指令");
  await until(() => turnStartedA);
  assert.equal(s.task(idA).status, "running");

  await s.engine.cancel(idA);
  assert.equal(s.task(idA).status, "cancelled");

  turnGateA.resolve({ status: 500, body: { error: "boom" } });
  await new Promise((r) => setTimeout(r, 30));
  assert.equal(s.task(idA).status, "cancelled", "500 rollback must not resurrect cancelled task");

  // Subcase B: NodeOffline after CancelTask
  const idB = await s.started("任务 B");
  await s.fake.events(idB, 1, [{ k: "turn_end", stop: "done" }]);
  const turnGateB = deferred<{ status: number; body?: unknown }>();
  let turnStartedB = false;
  s.fake.on["POST turns"] = () => {
    turnStartedB = true;
    return turnGateB.promise;
  };

  await s.engine.steer(idB, "第二轮指令 B");
  await until(() => turnStartedB);
  await s.engine.cancel(idB);
  assert.equal(s.task(idB).status, "cancelled");

  s.nodes.gone("local");
  turnGateB.reject(new Error("link dropped"));
  await new Promise((r) => setTimeout(r, 30));
  assert.equal(s.task(idB).status, "cancelled", "offline rollback must not resurrect cancelled task to waiting_node");

  // Subcase C: turn_end done already landed before /turns fails
  await s.fake.hello({ sessions: [] });
  const idC = await s.started("任务 C");
  await s.fake.events(idC, 1, [{ k: "turn_end", stop: "done" }]);
  const turnGateC = deferred<{ status: number; body?: unknown }>();
  let turnStartedC = false;
  s.fake.on["POST turns"] = () => {
    turnStartedC = true;
    return turnGateC.promise;
  };

  await s.engine.steer(idC, "第二轮指令 C");
  await until(() => turnStartedC);
  await s.fake.events(idC, 1, [{ k: "turn_end", stop: "done" }]);
  assert.equal(s.task(idC).status, "done");

  turnGateC.resolve({ status: 500, body: { error: "late error" } });
  await new Promise((r) => setTimeout(r, 30));
  assert.equal(s.task(idC).status, "done", "late /turns failure must not overwrite already-done task");
});

// ── BUG-03: CancelTask -> StartCleanup1 -> StartCleanup2 -> FinishCleanup1Fail ────────────────────────────────

test("BUG-03: cleanupTaskWorktree rejects concurrent deleting re-entry with 409 and rolls back cleanly on failure", async () => {
  const s = await setup();
  await s.fake.hello();
  await s.started("主仓任务", { repo: "/home/demo/repo" });
  const id = await s.started("工作树任务", { repo: "/home/demo/repo" });
  await s.engine.cancel(id);

  const wtPath = `/home/demo/repo/.ut-wt/${id}`;
  assert.equal(s.db.one<any>("SELECT state FROM worktrees WHERE node = 'local' AND path = ?", wtPath)!.state, "cleanable");

  const cleanupGate = deferred<{ status: number; body?: unknown }>();
  s.fake.on["POST /node/v1/worktrees/cleanup"] = () => cleanupGate.promise;

  // StartCleanup1
  const p1 = s.engine.cleanupWorktree("local", wtPath, "device:cli");
  await until(() => s.fake.sent(/worktrees\/cleanup$/).length === 1);
  assert.equal(s.db.one<any>("SELECT state FROM worktrees WHERE node = 'local' AND path = ?", wtPath)!.state, "deleting");

  // StartCleanup2 concurrently while Cleanup1 is in flight -> must fail with 409 immediately
  await assert.rejects(
    () => s.engine.cleanupWorktree("local", wtPath, "device:cli"),
    (err: unknown) => err instanceof TaskError && err.status === 409,
  );
  assert.equal(s.fake.sent(/worktrees\/cleanup$/).length, 1, "rejected re-entry must not issue a second node RPC");

  // FinishCleanup1Fail -> must roll back to 'cleanable' (never deadlocked in 'deleting')
  cleanupGate.resolve({ status: 200, body: { removed: false, error: "dirty worktree" } });
  await assert.rejects(
    () => p1,
    (err: unknown) => err instanceof TaskError && err.status === 502,
  );
  assert.equal(s.db.one<any>("SELECT state FROM worktrees WHERE node = 'local' AND path = ?", wtPath)!.state, "cleanable");

  // Retry succeeds once worktree is clean
  s.fake.on["POST /node/v1/worktrees/cleanup"] = () => ({ status: 200, body: { removed: true } });
  const doneWt = await s.engine.cleanupWorktree("local", wtPath, "device:cli");
  assert.equal(doneWt.state, "deleted");

  // Also verify 'kept' state follows identical CAS + rollback contract
  const keptPath = "/home/demo/repo/.ut-wt/kept-case";
  s.db.run(
    "INSERT INTO worktrees(node, path, task_id, repo, branch, state, created_at) VALUES ('local', ?, ?, '/home/demo/repo', 'sbot/kept', 'kept', ?)",
    keptPath, id, Date.now(),
  );
  const keptGate = deferred<{ status: number; body?: unknown }>();
  s.fake.on["POST /node/v1/worktrees/cleanup"] = () => keptGate.promise;
  const kp1 = s.engine.cleanupWorktree("local", keptPath, "device:cli");
  await assert.rejects(
    () => s.engine.cleanupWorktree("local", keptPath, "device:cli"),
    (err: unknown) => err instanceof TaskError && err.status === 409,
  );
  keptGate.resolve({ status: 500, body: { error: "io error" } });
  await assert.rejects(() => kp1);
  assert.equal(s.db.one<any>("SELECT state FROM worktrees WHERE node = 'local' AND path = ?", keptPath)!.state, "kept");
});

// ── BUG-04: HitQuotaPause -> StartQuotaResume -> FinishTurnFail ───────────────────────────────────────────────

test("BUG-04: quota resume non-offline /turns failure falls back to interrupted instead of silent done (timer & reopenPending)", async () => {
  const s = await setup();
  await s.fake.hello();

  // Subcase A: node online when quota timer fires
  const idA = await s.started("额度任务 A");
  const resets = Date.now() + 60_000;
  await s.fake.events(idA, 1, [
    { k: "quota", resets_at: resets, text: "limit" },
    { k: "turn_end", stop: "error", error: "quota" },
  ]);
  assert.equal(s.task(idA).status, "queued");

  s.fake.on["POST turns"] = () => ({ status: 500, body: { error: "turn failed" } });
  await s.fireTimers();
  assert.equal(s.task(idA).quota_until, null);
  assert.equal(s.task(idA).status, "interrupted", "quota resume failure must land in interrupted, never done");

  // Subcase B: node offline when quota timer fires, then reconnects and reopenPendingTasks runs sendTaskTurn
  const idB = await s.started("额度任务 B");
  await s.fake.events(idB, 1, [
    { k: "quota", resets_at: resets, text: "limit" },
    { k: "turn_end", stop: "error", error: "quota" },
  ]);
  s.nodes.gone("local");
  await s.fireTimers();
  assert.equal(s.task(idB).status, "waiting_node");
  assert.ok(s.db.kvGet(`task.reopen:${idB}`));

  s.fake.on["POST turns"] = () => ({ status: 500, body: { error: "reopen turn failed" } });
  await s.fake.hello({
    sessions: [{ ref: `s-${idB}-1`, task_id: idB, attempt: 1, agent: "claude", state: "idle" }],
  });
  await until(() => s.task(idB).status === "interrupted");
  assert.equal(s.task(idB).status, "interrupted", "reopenPending quota failure must land in interrupted, never done");
});

// ── BUG-05A: NodeRaisePermission -> NodeDisconnect -> NodeReconnectReconcile ──────────────────────────────────

test("BUG-05A: handleNodeReconcile trusts real-time hello.sessions state over stale task.was=waiting", async () => {
  const s = await setup();
  await s.fake.hello();
  const id = await s.started("重连核对任务");

  // NodeRaisePermission -> hub status = waiting
  await s.fake.post("/node/v1/permissions", {
    task_id: id,
    attempt: 1,
    request_id: "perm-reconcile-1",
    title: "跑测试",
    detail: {},
    options: [{ id: "allow_once", label: "允许", kind: "allow_once" }],
  });
  assert.equal(s.task(id).status, "waiting");

  // NodeDisconnect -> waiting_node with task.was = waiting
  s.nodes.gone("local");
  assert.equal(s.task(id).status, "waiting_node");
  assert.equal(s.db.kvGet(`task.was:${id}`), "waiting");

  // NodeReconnectReconcile reporting s.state = 'idle' -> must become 'done' (not deadlocked in 'waiting')
  await s.fake.hello({
    sessions: [{ ref: `s-${id}-1`, task_id: id, attempt: 1, agent: "claude", state: "idle" }],
  });
  assert.equal(s.task(id).status, "done", "real-time node idle must override stale task.was=waiting");

  // Also verify s.state = 'running' overrides stale task.was = 'waiting'
  s.db.run("UPDATE tasks SET status = 'waiting' WHERE id = ?", id);
  s.nodes.gone("local");
  assert.equal(s.db.kvGet(`task.was:${id}`), "waiting");
  await s.fake.hello({
    sessions: [{ ref: `s-${id}-1`, task_id: id, attempt: 1, agent: "claude", state: "running" }],
  });
  assert.equal(s.task(id).status, "running", "real-time node running must override stale task.was=waiting");
});

// ── BUG-05B: HitQuotaPause -> StartQuotaResume -> NodeDisconnect -> NodeReconnectReconcile -> FinishTurnFail ──

test("BUG-05B: handleNodeReconcile skips tasks with in-flight sendTaskTurn/openTaskSession so they are never falsely marked done", async () => {
  const s = await setup();
  await s.fake.hello();
  const id = await s.started("在途竞态任务");

  // HitQuotaPause
  await s.fake.events(id, 1, [
    { k: "quota", resets_at: Date.now() + 60_000, text: "limit" },
    { k: "turn_end", stop: "error", error: "quota" },
  ]);
  assert.equal(s.task(id).status, "queued");

  const turnGate = deferred<{ status: number; body?: unknown }>();
  let turnInFlight = false;
  s.fake.on["POST turns"] = () => {
    turnInFlight = true;
    return turnGate.promise;
  };

  // StartQuotaResume (leaves sendTaskTurn in flight)
  s.db.run("UPDATE timers SET due_at = ? WHERE status = 'pending' AND kind = 'task'", Date.now() - 1);
  new Scheduler().tick();
  s.engine.kick();
  await until(() => turnInFlight);
  assert.equal(s.task(id).status, "running");

  // NodeDisconnect
  s.nodes.gone("local");

  // NodeReconnectReconcile with node reporting session still 'idle' (never got /turns)
  await s.fake.hello({
    sessions: [{ ref: `s-${id}-1`, task_id: id, attempt: 1, agent: "claude", state: "idle" }],
  });
  assert.notEqual(s.task(id).status, "done", "reconcile must skip in-flight sendTaskTurn and never mark done");

  // FinishTurnFail
  turnGate.resolve({ status: 500, body: { error: "dropped" } });
  await until(() => s.task(id).status === "interrupted");
  assert.equal(s.task(id).status, "interrupted", "in-flight error path finalizes task to interrupted, never done");

  // Verify inFlightOps was cleared in finally: a subsequent reconnect now reconciles normally
  s.db.run("UPDATE tasks SET status = 'running' WHERE id = ?", id);
  await s.fake.hello({
    sessions: [{ ref: `s-${id}-1`, task_id: id, attempt: 1, agent: "claude", state: "idle" }],
  });
  assert.equal(s.task(id).status, "done");

  // Also verify openTaskSession in-flight is skipped by handleNodeReconcile (not falsely marked queued/interrupted)
  const openGate = deferred<{ status: number; body?: unknown }>();
  let openInFlight = false;
  s.fake.on["POST /node/v1/sessions"] = () => {
    openInFlight = true;
    return openGate.promise;
  };
  const tOpen = s.engine.start({ goal: "在途开会话任务" });
  const openId = String(tOpen.id);
  await until(() => openInFlight);
  assert.equal(s.task(openId).status, "running");

  // Reconnect while openTaskSession is still in flight -> must NOT flip status to 'queued'
  await s.fake.hello({ sessions: [] });
  assert.equal(s.task(openId).status, "running", "reconcile must skip in-flight openTaskSession");

  openGate.resolve({ status: 200, body: { session_ref: `s-${openId}-1`, workdir: "/home/demo" } });
  await until(() => s.task(openId).session_ref === `s-${openId}-1`);
  assert.equal(s.task(openId).status, "running");
});

// ── BUG-06: NodeRaisePermission -> StartDeliverPermOrSteer -> CancelTask -> FinishDeliverPermGoneOrOk ─────────

test("BUG-06: deliverApprovalAnswer (gone & ok) and TaskEngine.steer never resurrect cancelled tasks or enqueue reask", async () => {
  const s = await setup();
  await s.fake.hello();
  const opts = [
    { id: "allow_once", label: "允许", kind: "allow_once" },
    { id: "reject_once", label: "拒绝", kind: "reject_once" },
  ];

  // Subcase A: deliverApprovalAnswer res.gone after CancelTask
  const idA = await s.started("审批竞态 gone");
  const pA = await s.fake.post("/node/v1/permissions", {
    task_id: idA,
    attempt: 1,
    request_id: "perm-b6-gone",
    title: "执行命令",
    detail: {},
    options: opts,
  });
  const aidA = (pA.body as any).approval_id as number;
  assert.equal(s.task(idA).status, "waiting");

  const permGateA = deferred<{ status: number; body?: unknown }>();
  let permSentA = false;
  s.fake.on["POST permission"] = () => {
    permSentA = true;
    return permGateA.promise;
  };

  decide(s.db, aidA, { decision: "approve", by: { kind: "device", device_id: "cli" }, answer: { option_id: "allow_once" } });
  s.engine.kick();
  await until(() => permSentA);

  await s.engine.cancel(idA);
  assert.equal(s.task(idA).status, "cancelled");

  permGateA.resolve({ status: 200, body: { ok: false, gone: true } });
  await new Promise((r) => setTimeout(r, 30));
  assert.equal(s.task(idA).status, "cancelled", "res.gone must not overwrite cancelled task to interrupted");
  const reask = s.db.one("SELECT id FROM inbox WHERE source_msg_id = ?", `${aidA}:reask`);
  assert.equal(reask, undefined, "res.gone must not enqueue :reask for cancelled task");

  // Subcase B: deliverApprovalAnswer res.ok after CancelTask
  const idB = await s.started("审批竞态 ok");
  const pB = await s.fake.post("/node/v1/permissions", {
    task_id: idB,
    attempt: 1,
    request_id: "perm-b6-ok",
    title: "写文件",
    detail: {},
    options: opts,
  });
  const aidB = (pB.body as any).approval_id as number;
  const permGateB = deferred<{ status: number; body?: unknown }>();
  let permSentB = false;
  s.fake.on["POST permission"] = () => {
    permSentB = true;
    return permGateB.promise;
  };

  decide(s.db, aidB, { decision: "approve", by: { kind: "device", device_id: "cli" }, answer: { option_id: "allow_once" } });
  s.engine.kick();
  await until(() => permSentB);

  await s.engine.cancel(idB);
  assert.equal(s.task(idB).status, "cancelled");

  permGateB.resolve({ status: 200, body: { ok: true } });
  await new Promise((r) => setTimeout(r, 30));
  assert.equal(s.task(idB).status, "cancelled", "res.ok must not resurrect cancelled task to running");

  // Subcase C: TaskEngine.steer applied:true never resurrects a cancelled task,
  // and cleanly transitions waiting -> running when still waiting
  const idC = await s.started("插话竞态 steer");
  const steerGateC = deferred<{ status: number; body?: unknown }>();
  let steerSentC = false;
  s.fake.on["POST steer"] = () => {
    steerSentC = true;
    return steerGateC.promise;
  };
  const steerPromiseC = s.engine.steer(idC, "插一句话");
  await until(() => steerSentC);
  // Permission arrives mid-steer, then user cancels before /steer responds
  await s.fake.post("/node/v1/permissions", {
    task_id: idC,
    attempt: 1,
    request_id: "perm-b6-steer-cancel",
    title: "途中询问",
    detail: {},
    options: opts,
  });
  await s.engine.cancel(idC);
  assert.equal(s.task(idC).status, "cancelled");
  steerGateC.resolve({ status: 200, body: { applied: true } });
  const steerResC = await steerPromiseC;
  assert.equal(steerResC.applied, true);
  assert.equal(s.task(idC).status, "cancelled", "steer applied must never resurrect cancelled task");

  // Subcase D: when task is still waiting (not cancelled) as steer returns applied:true, conditional SQL sets running
  const idD = await s.started("插话正常恢复 running");
  const steerGateD = deferred<{ status: number; body?: unknown }>();
  let steerSentD = false;
  s.fake.on["POST steer"] = () => {
    steerSentD = true;
    return steerGateD.promise;
  };
  const steerPromiseD = s.engine.steer(idD, "继续跑");
  await until(() => steerSentD);
  s.db.run("UPDATE tasks SET status = 'waiting' WHERE id = ?", idD);
  steerGateD.resolve({ status: 200, body: { applied: true } });
  await steerPromiseD;
  assert.equal(s.task(idD).status, "running");
});

// ── #249 L-1: Initial openTaskSession NodeOffline -> reconnect must NOT strand task in queued (attempt=1) ───

test("#249 L-1: initial openTaskSession failing with NodeOffline persists task.reopen and auto-opens on reconnect", async () => {
  const s = await setup();
  await s.fake.hello();

  const openGate = deferred<{ status: number; body?: unknown }>();
  let openCalls = 0;
  s.fake.on["POST /node/v1/sessions"] = (b) => {
    openCalls++;
    if (openCalls === 1) return openGate.promise;
    return {
      status: 200,
      body: {
        session_ref: `s-${b.task_id}-${b.attempt}`,
        workdir: b.cwd,
      },
    };
  };

  const t = s.engine.start({ goal: "首次建 session 途中节点断线", base_branch: "sbot/base-1" });
  const id = String(t.id);
  await until(() => openCalls === 1);
  assert.equal(s.task(id).status, "running");
  assert.equal(s.task(id).attempt, 1);
  assert.equal(s.task(id).session_ref, null);

  // Node disconnects while initial POST /node/v1/sessions is in flight
  s.nodes.gone("local");
  openGate.reject(new NodeOffline("local"));

  await until(() => s.task(id).status === "waiting_node" && !!s.db.kvGet(`task.reopen:${id}`));
  assert.equal(s.task(id).attempt, 1);
  assert.equal(s.task(id).session_ref, null);
  assert.equal(s.db.one<any>("SELECT status FROM runs WHERE id = ?", `tr_${id}_1_1`)!.status, "failed");

  // Node reconnects -> handleNodeReconcile + reopenPendingTasks must auto-open attempt=2 (not strand in queued!)
  await s.fake.hello({ sessions: [] });
  await until(() => s.task(id).session_ref === `s-${id}-2`);

  assert.equal(s.task(id).status, "running");
  assert.equal(s.task(id).attempt, 2);
  assert.equal(s.db.kvGet(`task.reopen:${id}`), undefined, "task.reopen must be consumed");
  assert.equal(s.db.one<any>("SELECT status FROM runs WHERE id = ?", `tr_${id}_2_1`)!.status, "running");
  const secondOpen = s.fake.sent(/POST \/node\/v1\/sessions$/)[1]!.body;
  assert.match(String(secondOpen.prompt), /\[Base Branch: sbot\/base-1\]/, "base branch preserved on reconnect retry");
});

// ── #249 L-10: deliverTaskTurn must NOT mark inbox done when inFlightOps skips or openTaskSession fails ────

test("#249 L-10: deliverTaskTurn keeps inbox rows received when openTaskSession fails (500 / NodeOffline) or is skipped by inFlightOps", async () => {
  const s = await setup();
  await s.fake.hello();

  // Subcase A: openTaskSession fails with HTTP 500 -> inbox stays received and delivers once node recovers
  const idA = await s.started("L-10 失败不吞消息");
  await s.fake.events(idA, 1, [{ k: "turn_end", stop: "interrupted" }]);
  assert.equal(s.task(idA).status, "interrupted");

  let failOpen = true;
  s.fake.on["POST /node/v1/sessions"] = (b) => {
    if (failOpen) return { status: 500, body: { error: "temporary node error" } };
    return { status: 200, body: { session_ref: b.resume_ref ?? `s-${b.task_id}-${b.attempt}`, workdir: b.cwd } };
  };

  await s.engine.steer(idA, "千万别丢的指令 A");
  await until(() => s.task(idA).status === "failed");
  const inboxAfterFail = s.db.one<any>("SELECT status FROM inbox WHERE lane = ? AND kind = 'user'", `task:${idA}`)!;
  assert.equal(inboxAfterFail.status, "received", "inbox row must stay received when openTaskSession fails");

  // Node recovers; restore interrupted & kick -> message is delivered and THEN marked done
  failOpen = false;
  s.db.run("UPDATE tasks SET status = 'interrupted' WHERE id = ?", idA);
  await s.engine.idle();
  const inboxAfterOk = s.db.one<any>("SELECT status FROM inbox WHERE lane = ? AND kind = 'user'", `task:${idA}`)!;
  assert.equal(inboxAfterOk.status, "done");
  const okOpen = s.fake.sent(/POST \/node\/v1\/sessions$/).at(-1)!.body;
  assert.equal(okOpen.prompt, "千万别丢的指令 A");

  // Subcase B: openTaskSession fails with NodeOffline -> inbox stays received, delivered ONCE on reconnect
  const idB = await s.started("L-10 断线重连不丢不重");
  await s.fake.events(idB, 1, [{ k: "turn_end", stop: "interrupted" }]);
  const offlineGate = deferred<{ status: number; body?: unknown }>();
  let bOpenCalls = 0;
  s.fake.on["POST /node/v1/sessions"] = (b) => {
    bOpenCalls++;
    if (bOpenCalls === 1) return offlineGate.promise;
    return { status: 200, body: { session_ref: b.resume_ref ?? `s-${b.task_id}-${b.attempt}`, workdir: b.cwd } };
  };

  await s.engine.steer(idB, "断线期间保留的指令 B");
  await until(() => bOpenCalls === 1);
  s.nodes.gone("local");
  offlineGate.reject(new NodeOffline("local"));

  await until(() => s.task(idB).status === "waiting_node");
  assert.equal(s.db.kvGet(`task.reopen:${idB}`), undefined, "fromInbox open must not write duplicate task.reopen");
  assert.equal(
    s.db.one<any>("SELECT status FROM inbox WHERE lane = ? AND kind = 'user'", `task:${idB}`)!.status,
    "received",
  );

  // Reconnect without session -> reconciles to interrupted -> kick delivers inbox row ONCE
  await s.fake.hello({ sessions: [] });
  await until(() => s.db.one<any>("SELECT status FROM inbox WHERE lane = ? AND kind = 'user'", `task:${idB}`)!.status === "done");
  assert.equal(bOpenCalls, 2, "must open exactly once on reconnect without duplicate delivery");
  assert.equal(s.fake.sent(/POST \/node\/v1\/sessions$/).at(-1)!.body.prompt, "断线期间保留的指令 B");

  // Subcase C: inFlightOps skips openTaskSession -> inbox row must NOT be marked done
  const { deliverTaskTurn } = await import("../src/tasks/engine-session.ts");
  const idC = await s.started("L-10 inFlightOps 跳过不吞消息");
  await s.fake.events(idC, 1, [{ k: "turn_end", stop: "interrupted" }]);
  s.db.run(
    "INSERT INTO inbox(lane, kind, source, source_msg_id, payload_json, status, ts) VALUES (?, 'user', 'test', 'inflight-msg-1', ?, 'received', ?)",
    `task:${idC}`,
    JSON.stringify({ text: "在途期间别吞我" }),
    Date.now(),
  );
  const resSkipped = await deliverTaskTurn(
    {
      d: { db: s.db, h: s.h, nodes: s.nodes },
      stopping: new Set(),
      inFlightOps: new Set([idC]),
      text: new Map(),
      profiles: new Map(),
    },
    s.task(idC),
  );
  assert.equal(resSkipped, false);
  assert.equal(
    s.db.one<any>("SELECT status FROM inbox WHERE source_msg_id = 'inflight-msg-1'")!.status,
    "received",
    "inFlightOps early return must leave inbox row received",
  );
});

// ── #249 patchTask(status='cancelled') full cleanup & cancelTask stopping/session release ───────────────────

test("#249 patchTask(status='cancelled') delegates to full cancelTask cleanup and cancelTask cleans stopping + releases session on interrupt failure", async () => {
  const s = await setup();
  await s.fake.hello();

  // First task occupies repo so second task gets a worktree
  await s.started("占位任务", { repo: "/home/demo/repo-patch-cancel" });
  const id = await s.started("待 patchTask 取消的任务", { repo: "/home/demo/repo-patch-cancel" });
  const down = s.engine.start({
    goal: "依赖 patchTask 取消任务的下游",
    depends_on: [{ task_id: id, require_done: true }],
  });
  const downId = String(down.id);

  // Create pending approval card, pending timer, and queued inbox message on `id`
  const perm = await s.fake.post("/node/v1/permissions", {
    task_id: id,
    attempt: 1,
    request_id: "perm-patch-cancel",
    title: "确认执行",
    detail: {},
    options: [{ id: "allow_once", label: "允许", kind: "allow_once" }],
  });
  const aid = (perm.body as any).approval_id as number;
  s.db.run(
    "INSERT INTO timers(kind, lane, due_at, payload_json, status, created_by, task_id, ts) VALUES ('task', ?, ?, ?, 'pending', 'code', ?, ?)",
    `task:${id}`,
    Date.now() + 60_000,
    JSON.stringify({ op: "release", attempt: 1 }),
    id,
    Date.now(),
  );
  s.db.run(
    "INSERT INTO inbox(lane, kind, source, source_msg_id, payload_json, status, ts) VALUES (?, 'user', 'test', 'patch-cancel-msg', ?, 'received', ?)",
    `task:${id}`,
    JSON.stringify({ text: "取消前排队的指令" }),
    Date.now(),
  );

  // Simulate interrupt throwing an error to verify cancelTask cleans stopping in finally AND still releases session via DELETE!
  s.fake.on["POST interrupt"] = () => {
    throw new Error("interrupt transport glitch");
  };

  await s.engine.patchTask(id, { status: "cancelled", comment: "通过看板取消" });

  assert.equal(s.task(id).status, "cancelled");
  assert.equal(s.db.one<any>("SELECT status FROM approvals WHERE id = ?", aid)!.status, "invalidated", "approval card must be invalidated");
  assert.equal(s.db.one<any>("SELECT status FROM inbox WHERE source_msg_id = 'patch-cancel-msg'")!.status, "dropped", "inbox must be dropped");
  assert.equal(s.db.all("SELECT id FROM timers WHERE task_id = ? AND status = 'pending'", id).length, 0, "pending timers must be cancelled");
  assert.equal(
    s.db.one<any>("SELECT state FROM worktrees WHERE task_id = ?", id)!.state,
    "cleanable",
    "worktree must become cleanable",
  );
  assert.equal(s.db.one<any>("SELECT status FROM runs WHERE task_id = ?", id)!.status, "aborted", "running run must be aborted");
  assert.equal(
    s.fake.sent(new RegExp(`DELETE /node/v1/sessions/s-${id}-1$`)).length,
    1,
    "live node session must be released via DELETE even when interrupt fails",
  );
  assert.equal(
    s.db.one<any>("SELECT proc FROM task_sessions WHERE task_id = ? AND session_ref = ?", id, `s-${id}-1`)!.proc,
    "released",
  );
  assert.deepEqual(JSON.parse(s.db.kvGet(`task.broken_deps:${downId}`) ?? "[]"), [id], "broken dependents must be notified");
  const reviewNote = s.db.one<any>("SELECT body_json FROM run_items WHERE lane = ? AND name = 'review_comment'", `task:${id}`);
  assert.ok(reviewNote && String(reviewNote.body_json).includes("通过看板取消"), "accompanying comment preserved");

  // Also verify direct cancelTask on a `done` task with a still-live session releases it via DELETE,
  // and verify ctx.stopping is strictly cleaned up in finally when interrupt fails.
  const { cancelTask } = await import("../src/tasks/engine-finish.ts");
  const idStop = await s.started("验证 stopping finally 清理");
  const stoppingSet = new Set<string>();
  s.fake.on["POST interrupt"] = () => {
    throw new Error("interrupt boom");
  };
  await cancelTask(
    {
      d: { db: s.db, h: s.h, nodes: s.nodes },
      stopping: stoppingSet,
      inFlightOps: new Set(),
      text: new Map(),
      profiles: new Map(),
    },
    idStop,
  );
  assert.equal(stoppingSet.has(idStop), false, "cancelTask must remove id from ctx.stopping in finally even when interrupt fails");
  assert.equal(s.fake.sent(new RegExp(`DELETE /node/v1/sessions/s-${idStop}-1$`)).length, 1);

  s.fake.on["POST interrupt"] = () => ({ status: 200, body: {} });
  const idDone = await s.started("完成后取消释放会话");
  await s.fake.events(idDone, 1, [{ k: "turn_end", stop: "done" }]);
  assert.equal(s.db.one<any>("SELECT proc FROM task_sessions WHERE task_id = ?", idDone)!.proc, "live");
  await s.engine.cancel(idDone);
  assert.equal(s.fake.sent(new RegExp(`DELETE /node/v1/sessions/s-${idDone}-1$`)).length, 1);
  assert.equal(s.db.one<any>("SELECT proc FROM task_sessions WHERE task_id = ?", idDone)!.proc, "released");
});

// ── #249 handleTaskEvents: reject gapped/out-of-order batches before advancing acked ────────────────────────

test("#249 handleTaskEvents: rejects gapped from_seq > acked + 1 and intra-batch seq gaps without skipping earlier events", async () => {
  const s = await setup();
  await s.fake.hello();
  const id = await s.started("事件序号防空洞测试");

  // 1. Out-of-order batch starting at seq=2 before seq=0 -> must return 409 and NOT advance acked or apply event
  const gap0 = await s.fake.post(`/node/v1/tasks/${id}/events`, {
    attempt: 1,
    from_seq: 2,
    events: [{ seq: 2, ts: Date.now(), e: { k: "message", item: "m2", text: "超前到达" } }],
  });
  assert.equal(gap0.status, 409);
  assert.equal((gap0.body as any).expected_from_seq, 0);
  assert.equal(s.db.kvGet(`task.ev:${id}:1`), undefined, "acked must not advance on gapped batch");
  assert.equal(s.db.all("SELECT id FROM run_items WHERE lane = ?", `task:${id}`).length, 0);

  // 2. Deliver seq 0 and 1 contiguously -> accepted, acked = 1
  const ok01 = await s.fake.post(`/node/v1/tasks/${id}/events`, {
    attempt: 1,
    from_seq: 0,
    events: [
      { seq: 0, ts: Date.now(), e: { k: "message", item: "m0", text: "第0条" } },
      { seq: 1, ts: Date.now(), e: { k: "message", item: "m1", text: "第1条" } },
    ],
  });
  assert.equal(ok01.status, 200);
  assert.equal((ok01.body as any).acked, 1);

  // 3. Batch with gap (from_seq=3 when acked=1, missing seq=2) -> must return 409 and keep acked=1
  const gap2 = await s.fake.post(`/node/v1/tasks/${id}/events`, {
    attempt: 1,
    from_seq: 3,
    events: [{ seq: 3, ts: Date.now(), e: { k: "message", item: "m3", text: "跳号消息" } }],
  });
  assert.equal(gap2.status, 409);
  assert.equal((gap2.body as any).expected_from_seq, 2);
  assert.equal(s.db.kvGet(`task.ev:${id}:1`), "1");

  // 4. Intra-batch stray seq gap: [seq=2, seq=99 (corrupt), seq=4] -> applies seq=2, stops before gap (acked=2, seq=4 NOT applied)
  const intra = await s.fake.post(`/node/v1/tasks/${id}/events`, {
    attempt: 1,
    from_seq: 2,
    events: [
      { seq: 2, ts: Date.now(), e: { k: "message", item: "m2", text: "第2条" } },
      { seq: 99, ts: Date.now(), e: { k: "message", item: "m99", text: "乱号" } },
      { seq: 4, ts: Date.now(), e: { k: "message", item: "m4", text: "第4条" } },
    ],
  });
  assert.equal(intra.status, 200);
  assert.equal((intra.body as any).acked, 2);
  assert.equal(s.db.kvGet(`task.ev:${id}:1`), "2");

  // 5. Deliver seq=3 and seq=4 in order -> all 5 messages present in exact order!
  const ok34 = await s.fake.post(`/node/v1/tasks/${id}/events`, {
    attempt: 1,
    from_seq: 3,
    events: [
      { seq: 3, ts: Date.now(), e: { k: "message", item: "m3", text: "第3条" } },
      { seq: 4, ts: Date.now(), e: { k: "message", item: "m4", text: "第4条" } },
    ],
  });
  assert.equal(ok34.status, 200);
  assert.equal((ok34.body as any).acked, 4);
  const texts = s.db
    .all<any>("SELECT body_json FROM run_items WHERE lane = ? AND kind = 'assistant' ORDER BY id", `task:${id}`)
    .map((r) => JSON.parse(String(r.body_json)).text);
  assert.deepEqual(texts, ["第0条", "第1条", "第2条", "第3条", "第4条"]);
});

