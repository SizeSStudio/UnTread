// PD-08 M1 (#307): shared Store project sync + actions (createProject / patchProject / archiveProject /
// createThread({ project_id }) / patchThread(id, { project_id }) / startTask({ project_id })). Fictional data only.
import assert from "node:assert/strict";
import { describe, it } from "node:test";
import type { Project, Thread } from "../../../protocol/api/entities.ts";
import type { BootstrapRes } from "../../../protocol/api/stream.ts";
import type { Req, Res } from "../../../protocol/frames.ts";
import { makeActions } from "../src/conn/actions.ts";
import { Writes, type WriteConn } from "../src/conn/writes.ts";
import { Store } from "../src/store/store.ts";

interface SentReq {
  method: Req["method"];
  path: string;
  body?: unknown;
  client_op_id?: string;
  resolve: (r: Res) => void;
  reject: (e: Error) => void;
}

class FakeWriteConn implements WriteConn {
  live = true;
  sent: SentReq[] = [];
  #subs = new Set<(s: { s: string }) => void>();
  #id = 1;

  request(
    method: Req["method"],
    path: string,
    opts?: { query?: Record<string, string>; body?: unknown; client_op_id?: string },
  ): Promise<Res> {
    if (!this.live) return Promise.reject(new Error("offline"));
    return new Promise<Res>((resolve, reject) => {
      this.sent.push({
        method,
        path,
        body: opts?.body,
        client_op_id: opts?.client_op_id,
        resolve,
        reject,
      });
    });
  }

  subscribe(fn: (s: { s: string }) => void): () => void {
    this.#subs.add(fn);
    return () => this.#subs.delete(fn);
  }

  answer(index: number, status: number, body?: unknown, seq?: number): void {
    this.sent[index]!.resolve({
      t: "res",
      id: this.#id++,
      status,
      ...(body !== undefined ? { body } : {}),
      ...(seq !== undefined ? { seq } : {}),
    });
  }
}

const makeProject = (overrides: Partial<Project> = {}): Project => ({
  id: "prj_alpha",
  name: "核心项目",
  domain: "work",
  workspace_path: "/workspace/alpha",
  node_id: "local",
  default_executor: "claude",
  feishu_chat_ids: ["oc_fake_alpha"],
  sort_order: 1,
  status: "active",
  created_at: 1_000,
  updated_at: 1_000,
  ...overrides,
});

const makeThread = (overrides: Partial<Thread> = {}): Thread => ({
  id: "th_01",
  lane: "console:t:th_01",
  kind: "general",
  domain: "work",
  title: "讨论线程",
  matter_id: null,
  task_id: null,
  status: "open",
  pinned: false,
  created_at: 1_000,
  last_item_at: 2_000,
  project_id: null,
  ...overrides,
});

const makeBoot = (seq: number, projects: Project[], threads: Thread[] = []): BootstrapRes => ({
  seq,
  threads,
  timelines: {},
  runs: [],
  approvals: [],
  tasks: [],
  devices: [],
  projects,
});

describe("clients/shared Project store & actions (PD-08 M1 #307)", () => {
  it("hydrates projects on bootstrap and applies incremental ev upsert / archive / delete with seq dedupe", () => {
    const store = new Store();
    const p1 = makeProject();
    const p2 = makeProject({ id: "prj_beta", name: "个人计划", domain: "personal", feishu_chat_ids: [], sort_order: 2 });

    store.bootstrap(makeBoot(10, [p1, p2]));
    assert.equal(store.list("project").length, 2);
    assert.equal(store.get("project", "prj_alpha")?.data.name, "核心项目");
    assert.equal(store.get("project", "prj_beta")?.data.domain, "personal");

    // Stale seq <= 10 is dropped
    store.ev({
      t: "ev",
      seq: 9,
      ts: 1_500,
      entity: "project",
      id: "prj_alpha",
      op: "upsert",
      data: makeProject({ name: "过期名字" }),
    });
    assert.equal(store.get("project", "prj_alpha")?.data.name, "核心项目");

    // Newer seq updates project
    store.ev({
      t: "ev",
      seq: 11,
      ts: 2_000,
      entity: "project",
      id: "prj_alpha",
      op: "upsert",
      data: makeProject({ name: "核心项目 v2", status: "archived", updated_at: 2_000 }),
    });
    assert.equal(store.get("project", "prj_alpha")?.data.name, "核心项目 v2");
    assert.equal(store.get("project", "prj_alpha")?.data.status, "archived");

    // Delete ev removes project
    store.ev({ t: "ev", seq: 12, ts: 2_500, entity: "project", id: "prj_beta", op: "delete" });
    assert.equal(store.get("project", "prj_beta"), undefined);
    assert.equal(store.list("project").length, 1);
  });

  it("wires createProject, patchProject (optimistic + rollback + conflict), archiveProject, createThread/patchThread(project_id), and startTask(project_id)", async () => {
    const store = new Store();
    const conn = new FakeWriteConn();
    let opNum = 0;
    let clock = 5_000;
    const writes = new Writes({ conn, store, newId: () => `op_test_prj_${++opNum}` });
    const actions = makeActions(writes, store, () => "dev_client_01", () => ++clock);

    const p1 = makeProject();
    const t1 = makeThread();
    store.bootstrap(makeBoot(10, [p1], [t1]));

    // 1) createProject (confirmed)
    const createP = actions.createProject({
      name: "移动端改版",
      domain: "work",
      workspace_path: "/workspace/mobile",
      default_executor: "agy",
    });
    assert.equal(conn.sent.length, 1);
    assert.equal(conn.sent[0]!.method, "POST");
    assert.equal(conn.sent[0]!.path, "/api/v1/projects");
    const createdPrj = makeProject({
      id: "prj_mobile",
      name: "移动端改版",
      workspace_path: "/workspace/mobile",
      default_executor: "agy",
    });
    conn.answer(0, 200, { project: createdPrj }, 11);
    store.ev({ t: "ev", seq: 11, ts: clock, entity: "project", id: "prj_mobile", op: "upsert", data: createdPrj });
    const createRes = await createP;
    assert.equal(createRes.ok, true);
    assert.equal(store.get("project", "prj_mobile")?.data.name, "移动端改版");

    // 2) patchProject (optimistic immediately visible, then settles when ev arrives)
    const patchP = actions.patchProject("prj_alpha", { name: "核心底座", sort_order: 0 });
    assert.equal(store.get("project", "prj_alpha")?.data.name, "核心底座");
    assert.equal(store.get("project", "prj_alpha")?.pending, "op_test_prj_2");
    assert.equal(conn.sent[1]!.method, "PATCH");
    assert.equal(conn.sent[1]!.path, "/api/v1/projects/prj_alpha");
    const patchedPrj = makeProject({ name: "核心底座", sort_order: 0, updated_at: 6_000 });
    conn.answer(1, 200, { project: patchedPrj }, 12);
    store.ev({ t: "ev", seq: 12, ts: 6_000, entity: "project", id: "prj_alpha", op: "upsert", data: patchedPrj });
    const patchRes = await patchP;
    assert.equal(patchRes.ok, true);
    assert.equal(store.get("project", "prj_alpha")?.pending, undefined);
    assert.equal(store.get("project", "prj_alpha")?.data.sort_order, 0);

    // 3) patchProject 409 conflict rolls back optimistic overlay and hydrates hub's current project
    const conflictP = actions.patchProject("prj_alpha", { domain: "personal" });
    assert.equal(store.get("project", "prj_alpha")?.data.domain, "personal");
    conn.answer(
      2,
      409,
      { error: "私人域项目不可绑定飞书群（§读5.1）", project: patchedPrj },
    );
    const conflictRes = await conflictP;
    assert.equal(conflictRes.ok, false);
    assert.equal(store.get("project", "prj_alpha")?.data.domain, "work");
    assert.equal(store.get("project", "prj_alpha")?.pending, undefined);

    // 4) archiveProject (optimistic status -> archived, then settles)
    const archP = actions.archiveProject("prj_mobile");
    assert.equal(store.get("project", "prj_mobile")?.data.status, "archived");
    assert.equal(conn.sent[3]!.method, "POST");
    assert.equal(conn.sent[3]!.path, "/api/v1/projects/prj_mobile/archive");
    const archivedPrj = { ...createdPrj, status: "archived" as const, updated_at: 7_000 };
    conn.answer(3, 200, { project: archivedPrj }, 13);
    store.ev({ t: "ev", seq: 13, ts: 7_000, entity: "project", id: "prj_mobile", op: "upsert", data: archivedPrj });
    const archRes = await archP;
    assert.equal(archRes.ok, true);
    assert.equal(store.get("project", "prj_mobile")?.data.status, "archived");

    // 5) patchThread(id, { project_id }) optimistically binds and unbinds project_id
    const bindThreadP = actions.patchThread("th_01", { project_id: "prj_alpha" });
    assert.equal(store.get("thread", "th_01")?.data.project_id, "prj_alpha");
    assert.deepEqual(conn.sent[4]!.body, { project_id: "prj_alpha" });
    const boundThread = makeThread({ project_id: "prj_alpha" });
    conn.answer(4, 200, { thread: boundThread }, 14);
    store.ev({ t: "ev", seq: 14, ts: 8_000, entity: "thread", id: "th_01", op: "upsert", data: boundThread });
    assert.equal((await bindThreadP).ok, true);
    assert.equal(store.get("thread", "th_01")?.data.project_id, "prj_alpha");

    const unbindThreadP = actions.patchThread("th_01", { project_id: null });
    assert.equal(store.get("thread", "th_01")?.data.project_id, null);
    conn.answer(5, 200, { thread: makeThread({ project_id: null }) }, 15);
    store.ev({ t: "ev", seq: 15, ts: 8_500, entity: "thread", id: "th_01", op: "upsert", data: makeThread({ project_id: null }) });
    assert.equal((await unbindThreadP).ok, true);
    assert.equal(store.get("thread", "th_01")?.data.project_id, null);

    // 6) createThread({ project_id }) optimistically carries project_id and inherits personal project domain
    const personalPrj = makeProject({ id: "prj_life", name: "个人阅读", domain: "personal", feishu_chat_ids: [] });
    store.ev({ t: "ev", seq: 16, ts: 9_000, entity: "project", id: "prj_life", op: "upsert", data: personalPrj });
    const createThreadP = actions.createThread({ title: "读书笔记", project_id: "prj_life" });
    const optimisticThread = store.get("thread", "op:op_test_prj_7")?.data;
    assert.equal(optimisticThread?.project_id, "prj_life");
    assert.equal(optimisticThread?.domain, "personal");
    const realThread = makeThread({ id: "th_life01", lane: "console:t:th_life01", domain: "personal", title: "读书笔记", project_id: "prj_life" });
    conn.answer(6, 200, { thread: realThread }, 17);
    store.ev({ t: "ev", seq: 17, ts: 9_500, entity: "thread", id: "th_life01", op: "upsert", data: realThread });
    assert.equal((await createThreadP).ok, true);
    assert.equal(store.get("thread", "th_life01")?.data.project_id, "prj_life");

    // 7) startTask({ goal, project_id }) sends project_id cleanly
    const startTaskP = actions.startTask({ goal: "补齐客户端项目树接口", project_id: "prj_alpha" });
    assert.equal(conn.sent[7]!.method, "POST");
    assert.equal(conn.sent[7]!.path, "/api/v1/tasks");
    assert.deepEqual(conn.sent[7]!.body, { goal: "补齐客户端项目树接口", project_id: "prj_alpha" });
    conn.answer(7, 200, { task: { id: "t1", project_id: "prj_alpha" } }, 18);
    store.beat(18);
    assert.equal((await startTaskP).ok, true);
  });
});
