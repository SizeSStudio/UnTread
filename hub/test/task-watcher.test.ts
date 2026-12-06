// Wave 2: Declarative External Watcher tests (Eta #1285, zero VM):
// - Pure `evaluateMatch` JSON condition tree (`eq`, `neq`, `in`, `contains`, `gt`, `lt`, `all`, `any`, `not`, dotted paths)
// - Pure `stepWatch` state transition evaluator (only wakes on wake:true transition, timeout, or max_probe_failures)
// - Bounded HTTP probe (<= 16 KiB hard limit, AbortSignal timeout)
// - Integrated `TaskWatcher` + `TaskEngine` (`setWatch`, 0-slot live session release, node reconcile safety, timer op="watch")
// All data is fictional.
import { test } from "node:test";
import assert from "node:assert/strict";
import { createServer } from "node:http";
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
import { Scheduler } from "../src/timers/schedule.ts";
import {
  evaluateMatch,
  MAX_WATCH_PROBE_BYTES,
  parseWatchState,
  probeHttpJson,
  stepWatch,
  summarizeCiRollup,
  validateWatchSpec,
  type ExternalWatchSpec,
  type WatchProbeResult,
} from "../src/tasks/watcher.ts";

class FakeNode implements NodePeer {
  readonly id: string;
  readonly got: { method: string; path: string; body: any }[] = [];
  #api: ReturnType<typeof createApi>;
  #n = 1;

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
          workdir: b.cwd,
        },
      } as Res;
    }
    if (method === "DELETE") return { t: "res", id: 0, status: 200, body: { released: true } } as Res;
    if (/\/turns$/.test(path)) return { t: "res", id: 0, status: 200, body: {} } as Res;
    return { t: "res", id: 0, status: 404, body: { error: "no route" } } as Res;
  }

  caller(): DispatchCaller {
    return { device_id: this.id, role: "node", peer: this };
  }

  post(path: string, body: unknown) {
    return this.#api.dispatch({ t: "req", id: this.#n++, method: "POST", path, body } as Req, this.caller());
  }

  hello(extra: Partial<Hello> = {}) {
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
      ...extra,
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

test("evaluateMatch: declarative JSON condition tree with dotted paths and prototype safety", () => {
  const sample = {
    state: "OPEN",
    ci: "green",
    review: { decision: "APPROVED", count: 2 },
    labels: ["ready", "v0.27"],
    title: "feat: add declarative watcher",
    checks: [{ name: "unit", state: "SUCCESS" }],
  };

  assert.equal(evaluateMatch(sample, { path: "state", eq: "OPEN" }), true);
  assert.equal(evaluateMatch(sample, { path: "state", neq: "CLOSED" }), true);
  assert.equal(evaluateMatch(sample, { path: "ci", in: ["green", "red"] }), true);
  assert.equal(evaluateMatch(sample, { path: "labels", contains: "v0.27" }), true);
  assert.equal(evaluateMatch(sample, { path: "title", contains: "watcher" }), true);
  assert.equal(evaluateMatch(sample, { path: "review.count", gt: 1, lt: 5 }), true);
  assert.equal(evaluateMatch(sample, { path: "review.count", gt: 2 }), false);
  assert.equal(evaluateMatch(sample, { path: "checks.0.state", eq: "SUCCESS" }), true);

  assert.equal(
    evaluateMatch(sample, {
      all: [
        { path: "state", eq: "OPEN" },
        { any: [{ path: "ci", eq: "green" }, { path: "ci", eq: "none" }] },
        { not: { path: "labels", contains: "wip" } },
      ],
    }),
    true,
  );
  assert.equal(
    evaluateMatch(sample, {
      all: [
        { path: "state", eq: "OPEN" },
        { not: { path: "review.decision", eq: "APPROVED" } },
      ],
    }),
    false,
  );

  // Prototype pollution / dangerous paths always resolve to undefined (never match)
  assert.equal(evaluateMatch(sample, { path: "__proto__.toString" }), false);
  assert.equal(evaluateMatch(sample, { path: "constructor.name", eq: "Object" }), false);
});

test("stepWatch: wakes strictly on wake:true transition, timeout, or consecutive probe failure limit", () => {
  const spec: ExternalWatchSpec = {
    kind: "github_pr",
    target: "https://github.com/example/demo/pull/42",
    initial: "pending",
    states: {
      pending: { label: "等待 CI", interval_ms: 60_000, match: { path: "ci", eq: "pending" } },
      building: { label: "构建中", interval_ms: 30_000, wake: false, match: { path: "ci", eq: "building" } },
      ready: {
        label: "CI 绿且已审过",
        interval_ms: 60_000,
        wake: true,
        match: { all: [{ path: "ci", eq: "green" }, { path: "review", eq: "APPROVED" }] },
      },
      failed: { label: "CI 红灯", interval_ms: 60_000, wake: true, match: { path: "ci", eq: "red" } },
    },
    timeout_ms: 600_000,
    max_probe_failures: 3,
    handoff: { action: "merge_or_fix", pr: 42 },
  };

  // Unchanged in initial state -> no wake
  const s1 = stepWatch(spec, "pending", { ok: true, data: { ci: "pending" } }, { startedAt: 1000, now: 2000 });
  assert.equal(s1.nextState, "pending");
  assert.equal(s1.changed, false);
  assert.equal(s1.wake, false);
  assert.equal(s1.reason, "unchanged");

  // Transition to non-wake state `building` -> changed=true, wake=false
  const s2 = stepWatch(spec, "pending", { ok: true, data: { ci: "building" } }, { startedAt: 1000, now: 3000 });
  assert.equal(s2.nextState, "building");
  assert.equal(s2.changed, true);
  assert.equal(s2.wake, false);
  assert.equal(s2.reason, "state_changed");

  // Probe failures below limit -> no wake; consecutive failure counter increments
  const f1 = stepWatch(spec, "building", { ok: false, error: "503" }, { consecutiveFailures: 0, startedAt: 1000, now: 4000 });
  assert.equal(f1.wake, false);
  assert.equal(f1.consecutiveFailures, 1);
  const f2 = stepWatch(spec, "building", { ok: false, error: "503" }, { consecutiveFailures: 1, startedAt: 1000, now: 5000 });
  assert.equal(f2.wake, false);
  assert.equal(f2.consecutiveFailures, 2);

  // 3rd consecutive probe failure hits max_probe_failures=3 -> WAKE!
  const f3 = stepWatch(spec, "building", { ok: false, error: "503" }, { consecutiveFailures: 2, startedAt: 1000, now: 6000 });
  assert.equal(f3.wake, true);
  assert.equal(f3.reason, "max_probe_failures");
  assert.equal(f3.consecutiveFailures, 3);

  // Transition into wake:true state -> WAKE!
  const okWake = stepWatch(
    spec,
    "building",
    { ok: true, data: { ci: "green", review: "APPROVED" } },
    { consecutiveFailures: 2, startedAt: 1000, now: 7000 },
  );
  assert.equal(okWake.nextState, "ready");
  assert.equal(okWake.changed, true);
  assert.equal(okWake.wake, true);
  assert.equal(okWake.reason, "matched_wake");
  assert.equal(okWake.consecutiveFailures, 0);

  // Staying in an already-matched wake:true state does NOT re-wake (strict transition-only)
  const stayReady = stepWatch(spec, "ready", { ok: true, data: { ci: "green", review: "APPROVED" } });
  assert.equal(stayReady.changed, false);
  assert.equal(stayReady.wake, false);

  // Timeout triggers wake regardless of current state
  const timedOut = stepWatch(spec, "building", { ok: true, data: { ci: "building" } }, { startedAt: 1000, now: 601_000 });
  assert.equal(timedOut.wake, true);
  assert.equal(timedOut.reason, "timeout");
});

test("probeHttpJson: parses bounded JSON and enforces 16 KiB hard response size cap", async () => {
  const srv = createServer((req, res) => {
    if (req.url === "/ok") {
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({ deploy: "ready", version: 3 }));
      return;
    }
    if (req.url === "/huge") {
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({ blob: "a".repeat(MAX_WATCH_PROBE_BYTES + 1024) }));
      return;
    }
    res.writeHead(500);
    res.end("err");
  });

  await new Promise<void>((resolve) => srv.listen(0, "127.0.0.1", () => resolve()));
  const addr = srv.address() as { port: number };
  const baseUrl = `http://127.0.0.1:${addr.port}`;

  try {
    const baseSpec: Omit<ExternalWatchSpec, "target"> = {
      kind: "http",
      initial: "wait",
      states: { wait: { label: "wait", interval_ms: 1000 } },
      timeout_ms: 10_000,
      max_probe_failures: 2,
      handoff: "done",
    };

    const ok = await probeHttpJson({ ...baseSpec, target: `${baseUrl}/ok` }, AbortSignal.timeout(3000));
    assert.equal(ok.ok, true);
    if (ok.ok) assert.deepEqual(ok.data, { deploy: "ready", version: 3 });

    const huge = await probeHttpJson({ ...baseSpec, target: `${baseUrl}/huge` }, AbortSignal.timeout(3000));
    assert.equal(huge.ok, false);
    if (!huge.ok) assert.match(huge.error, /16384 bytes limit/);

    const fail500 = await probeHttpJson({ ...baseSpec, target: `${baseUrl}/err` }, AbortSignal.timeout(3000));
    assert.equal(fail500.ok, false);
    if (!fail500.ok) assert.equal(fail500.status, 500);
  } finally {
    await new Promise<void>((resolve) => srv.close(() => resolve()));
  }
});

test("TaskEngine + TaskWatcher: setWatch releases live session to 0 slots, survives reconcile, and wakes with handoff on timer op='watch'", async () => {
  const { h, db } = await ambientHome("task-watcher", { "people.yaml": "owner:\n  name: 小测\n" });
  useConfigDir(h.config);
  loadAll();
  refreshKnown();
  setAdminSink(() => {});

  let fakeNow = 1_700_000_000_000;
  const probeQueue: WatchProbeResult[] = [
    { ok: true, data: { stage: "building", pct: 40 } },
    { ok: true, data: { stage: "deployed", pct: 100 } },
  ];
  let probeCalls = 0;

  const nodes = new NodeRegistry({ db, hubSha: () => "hubsha1111", tools: nodeTools });
  const engine = new TaskEngine({
    db,
    h,
    nodes,
    now: () => fakeNow,
    watchProbe: async () => {
      probeCalls++;
      return probeQueue.shift() ?? { ok: true, data: { stage: "building" } };
    },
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

  const fireWatchTimers = async () => {
    db.run("UPDATE timers SET due_at = ? WHERE status = 'pending' AND kind = 'task'", Date.now() - 1);
    new Scheduler().tick();
    await engine.idle();
  };

  try {
    // 1. Start task and wait for its live node session
    const t = engine.start({ goal: "等待生产灰度发布完成并做冒烟验收" });
    const tid = String(t.id);
    await until(() => !!db.one("SELECT session_ref FROM tasks WHERE id = ?", tid)?.session_ref);
    assert.equal(db.one<any>("SELECT proc FROM task_sessions WHERE task_id = ?", tid)!.proc, "live");

    // 2. Register declarative external watch -> MUST release live node session to 0 slots & schedule `watch` timer!
    const spec: ExternalWatchSpec = {
      kind: "http",
      target: "https://status.example.invalid/deploy/42",
      initial: "queued",
      states: {
        queued: { label: "排队中", interval_ms: 5_000 },
        building: { label: "构建中", interval_ms: 10_000, wake: false, match: { path: "stage", eq: "building" } },
        deployed: {
          label: "发布完成",
          interval_ms: 10_000,
          wake: true,
          match: { all: [{ path: "stage", eq: "deployed" }, { path: "pct", gt: 99 }] },
        },
      },
      timeout_ms: 300_000,
      max_probe_failures: 3,
      handoff: { next_step: "run_smoke_tests", env: "staging" },
    };
    const watchState = await engine.setWatch(tid, spec);
    assert.equal(watchState.active, true);
    assert.equal(watchState.current_state, "queued");

    // Verify DELETE /node/v1/sessions/:ref was sent and proc='released' (0 active slots!)
    assert.ok(node.got.some((g) => g.method === "DELETE" && g.path.includes("/node/v1/sessions/")), "live session must be released");
    assert.equal(db.one<any>("SELECT proc FROM task_sessions WHERE task_id = ?", tid)!.proc, "released");
    assert.equal(db.one<any>("SELECT status FROM tasks WHERE id = ?", tid)!.status, "waiting");

    // Verify node reconnect / reconcile with empty sessions does NOT falsely mark watched task interrupted!
    await node.hello({ sessions: [] });
    assert.equal(db.one<any>("SELECT status FROM tasks WHERE id = ?", tid)!.status, "waiting");

    // 3. First timer fire: transitions queued -> building (wake=false) -> reschedules timer, does NOT wake task!
    fakeNow += 5_000;
    const opensBefore = node.got.filter((g) => g.method === "POST" && g.path === "/node/v1/sessions").length;
    await fireWatchTimers();
    assert.equal(probeCalls, 1);
    const after1 = parseWatchState(db.one<any>("SELECT watch_json FROM tasks WHERE id = ?", tid)!.watch_json)!;
    assert.equal(after1.active, true);
    assert.equal(after1.current_state, "building");
    assert.equal(node.got.filter((g) => g.method === "POST" && g.path === "/node/v1/sessions").length, opensBefore, "intermediate state must not wake task");

    // 4. Second timer fire: transitions building -> deployed (wake=true) -> wakes task with structured handoff!
    fakeNow += 10_000;
    await fireWatchTimers();
    assert.equal(probeCalls, 2);

    await until(
      () => node.got.filter((g) => g.method === "POST" && g.path === "/node/v1/sessions").length === opensBefore + 1,
      3000,
      "session resumed by watch wake",
    );
    const resumeCall = node.got.filter((g) => g.method === "POST" && g.path === "/node/v1/sessions").at(-1)!;
    assert.equal(resumeCall.body.resume_ref, `s-${tid}-1`, "watch wake resumes the released session");
    assert.match(String(resumeCall.body.prompt), /【外部监听唤醒】/);
    assert.match(String(resumeCall.body.prompt), /run_smoke_tests/);
    assert.match(String(resumeCall.body.prompt), /building → deployed/);

    const after2 = parseWatchState(db.one<any>("SELECT watch_json FROM tasks WHERE id = ?", tid)!.watch_json)!;
    assert.equal(after2.active, false);
    assert.equal(after2.wake_reason, "matched_wake");
  } finally {
    engine.stopLoop();
    db.close();
  }
});

test("#249 watcher: evaluateMatch & validateWatchSpec reject vacuous empty all/any; summarizeCiRollup never returns vacuous green", () => {
  // 1. evaluateMatch guard against vacuous true on empty all/any
  assert.equal(evaluateMatch({ ci: "green" }, { all: [] }), false);
  assert.equal(evaluateMatch({ ci: "green" }, { any: [] }), false);

  // 2. validateWatchSpec rejects empty all/any, nested empty all/any, and malformed match objects
  const makeSpec = (match: unknown): ExternalWatchSpec => ({
    kind: "http",
    target: "https://status.example.invalid/job/1",
    initial: "wait",
    states: {
      wait: { label: "等待", interval_ms: 5_000 },
      done: { label: "完成", interval_ms: 5_000, wake: true, match: match as any },
    },
    timeout_ms: 60_000,
    max_probe_failures: 3,
    handoff: "ok",
  });

  for (const bad of [
    { all: [] },
    { any: [] },
    { not: { all: [] } },
    { all: [{ any: [] }] },
    {},
    { path: "" },
    { path: "ci", gt: Number.NaN },
  ]) {
    assert.throws(
      () => validateWatchSpec(makeSpec(bad)),
      (err: unknown) => err instanceof TaskError && err.status === 400,
      `validateWatchSpec must reject ${JSON.stringify(bad)}`,
    );
  }

  // 3. summarizeCiRollup never returns vacuous "green" on malformed or unrecognized entries
  assert.equal(summarizeCiRollup(undefined), "none");
  assert.equal(summarizeCiRollup(null), "none");
  assert.equal(summarizeCiRollup([]), "none");
  assert.equal(summarizeCiRollup([null]), "none");
  assert.equal(summarizeCiRollup([{}]), "none");
  assert.equal(summarizeCiRollup([null, {}, { name: "only-name" }]), "none");
  assert.equal(summarizeCiRollup([123, "ok"]), "none");

  assert.equal(summarizeCiRollup([{ status: "COMPLETED", conclusion: "" }]), "pending");
  assert.equal(summarizeCiRollup([{ status: "COMPLETED" }]), "pending");
  assert.equal(summarizeCiRollup([{ conclusion: "MYSTERY_STATE" }]), "pending");
  assert.equal(summarizeCiRollup([{ status: "UNKNOWN_STATUS" }]), "pending");
  assert.equal(summarizeCiRollup([{ status: "IN_PROGRESS", conclusion: null }]), "pending");
  assert.equal(summarizeCiRollup([{ state: "PENDING" }]), "pending");
  assert.equal(summarizeCiRollup([{ status: "COMPLETED", conclusion: "SUCCESS" }, null]), "pending");
  assert.equal(summarizeCiRollup([{ status: "COMPLETED", conclusion: "SUCCESS" }, {}]), "pending");
  assert.equal(summarizeCiRollup([{ status: "COMPLETED", conclusion: "SUCCESS" }, { conclusion: "UNRECOGNIZED" }]), "pending");

  assert.equal(
    summarizeCiRollup([
      { status: "COMPLETED", conclusion: "SUCCESS" },
      { state: "SUCCESS" },
      { status: "COMPLETED", conclusion: "SKIPPED" },
      { status: "COMPLETED", conclusion: "NEUTRAL" },
    ]),
    "green",
  );
  assert.equal(
    summarizeCiRollup([
      { conclusion: "UNRECOGNIZED" },
      { status: "COMPLETED", conclusion: "FAILURE" },
    ]),
    "red",
  );
});

test("#249 watcher: concurrent cancel/clearWatch during register() or poll() never resurrects watch_json, timers, or wakes", async () => {
  const { h, db } = await ambientHome("task-watcher-race", { "people.yaml": "owner:\n  name: 小测\n" });
  useConfigDir(h.config);
  loadAll();
  refreshKnown();
  setAdminSink(() => {});

  let fakeNow = 1_700_000_000_000;
  let probeResolve: ((r: WatchProbeResult) => void) | undefined;
  let probeStarted = false;

  const nodes = new NodeRegistry({ db, hubSha: () => "hubsha1111", tools: nodeTools });
  const engine = new TaskEngine({
    db,
    h,
    nodes,
    now: () => fakeNow,
    watchProbe: () => {
      probeStarted = true;
      return new Promise<WatchProbeResult>((resolve) => {
        probeResolve = resolve;
      });
    },
  });
  const api = createApi({
    db,
    blobs: h.blobs,
    hubSha: () => "hubsha1111",
    authorize,
    tasks: engine,
    node: nodeRoutes({ blobs: h.blobs, nodes, engine }),
  });

  let deleteGate: (() => void) | undefined;
  let deleteStarted = false;
  const node = new FakeNode("local", api);
  const origReq = node.request.bind(node);
  node.request = async (method, path, body) => {
    if (method === "DELETE" && deleteGate === undefined && path.includes("race-reg")) {
      deleteStarted = true;
      await new Promise<void>((resolve) => {
        deleteGate = resolve;
      });
    }
    return origReq(method, path, body);
  };
  await node.hello();

  const makeSpec = (): ExternalWatchSpec => ({
    kind: "http",
    target: "https://status.example.invalid/deploy/race",
    initial: "waiting",
    states: {
      waiting: { label: "等待", interval_ms: 5_000 },
      ready: { label: "就绪", interval_ms: 5_000, wake: true, match: { path: "done", eq: true } },
    },
    timeout_ms: 300_000,
    max_probe_failures: 3,
    handoff: "wake up",
  });

  try {
    // Subcase A: cancel() arrives while register() is awaiting DELETE /node/v1/sessions/:ref
    const tReg = engine.start({ goal: "注册监听竞态取消" });
    const idReg = String(tReg.id);
    await until(() => !!db.one("SELECT session_ref FROM tasks WHERE id = ?", idReg)?.session_ref);
    // Point session_ref so FakeNode delays DELETE
    db.run("UPDATE tasks SET session_ref = ? WHERE id = ?", "s-race-reg-1", idReg);

    const regPromise = engine.setWatch(idReg, makeSpec());
    await until(() => deleteStarted, 3000, "register DELETE started");
    await engine.cancel(idReg);
    assert.equal(db.one<any>("SELECT status FROM tasks WHERE id = ?", idReg)!.status, "cancelled");
    deleteGate!();

    await assert.rejects(
      () => regPromise,
      (err: unknown) => err instanceof TaskError && err.status === 409,
      "register() must fail with 409 when task was cancelled during session release",
    );
    assert.equal(
      db.all("SELECT id FROM timers WHERE task_id = ? AND status = 'pending'", idReg).length,
      0,
      "cancelled task must have ZERO pending watch timers scheduled",
    );
    assert.equal(parseWatchState(db.one<any>("SELECT watch_json FROM tasks WHERE id = ?", idReg)!.watch_json)?.active ?? false, false);

    // Subcase B: cancel() arrives while poll() is awaiting probe (non-wake AND wake results)
    for (const probeOutcome of [{ ok: true, data: { done: false } } as WatchProbeResult, { ok: true, data: { done: true } } as WatchProbeResult]) {
      probeStarted = false;
      probeResolve = undefined;
      const tPoll = engine.start({ goal: `轮询竞态取消 ${JSON.stringify(probeOutcome)}` });
      const idPoll = String(tPoll.id);
      await until(() => !!db.one("SELECT session_ref FROM tasks WHERE id = ?", idPoll)?.session_ref);
      await engine.setWatch(idPoll, makeSpec());

      db.run("UPDATE timers SET due_at = ? WHERE task_id = ? AND status = 'pending'", Date.now() - 1, idPoll);
      new Scheduler().tick();
      engine.kick();
      await until(() => probeStarted, 3000, "poll probe started");

      await engine.cancel(idPoll);
      probeResolve!(probeOutcome);
      await engine.idle();

      const row = db.one<any>("SELECT status, watch_json FROM tasks WHERE id = ?", idPoll)!;
      assert.equal(row.status, "cancelled", "poll must not overwrite cancelled status");
      assert.equal(parseWatchState(row.watch_json)?.active ?? false, false, "poll must not resurrect watch_json.active");
      assert.equal(
        db.all("SELECT id FROM timers WHERE task_id = ? AND status = 'pending'", idPoll).length,
        0,
        "poll must not schedule another watch timer after cancel",
      );
      assert.equal(
        db.all("SELECT id FROM inbox WHERE lane = ? AND source = 'watch'", `task:${idPoll}`).length,
        0,
        "poll must not ingest a watch wake turn into a cancelled task",
      );
    }

    // Subcase C: clearWatch() arrives while poll() is awaiting probe (must not re-activate watch or schedule timer)
    probeStarted = false;
    probeResolve = undefined;
    const tClear = engine.start({ goal: "轮询竞态 clearWatch" });
    const idClear = String(tClear.id);
    await until(() => !!db.one("SELECT session_ref FROM tasks WHERE id = ?", idClear)?.session_ref);
    await engine.setWatch(idClear, makeSpec());

    db.run("UPDATE timers SET due_at = ? WHERE task_id = ? AND status = 'pending'", Date.now() - 1, idClear);
    new Scheduler().tick();
    engine.kick();
    await until(() => probeStarted, 3000, "clearWatch poll probe started");

    engine.clearWatch(idClear);
    probeResolve!({ ok: true, data: { done: false } });
    await engine.idle();

    const clearedRow = db.one<any>("SELECT watch_json FROM tasks WHERE id = ?", idClear)!;
    assert.equal(parseWatchState(clearedRow.watch_json)?.active, false, "cleared watch must stay inactive after in-flight poll completes");
    assert.equal(
      db.all("SELECT id FROM timers WHERE task_id = ? AND status = 'pending'", idClear).length,
      0,
      "cleared watch must not reschedule another timer",
    );
  } finally {
    engine.stopLoop();
    db.close();
  }
});

