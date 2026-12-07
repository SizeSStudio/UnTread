// PD-08 M1 (#307): additive Project container protocol contract tests.
import { test } from "node:test";
import assert from "node:assert/strict";
import { z } from "zod";
import { ENTITY_DATA, ENTITY_NAMES, Project, Task, Thread } from "../api/entities.ts";
import * as projects from "../api/projects.ts";
import { BootstrapRes } from "../api/stream.ts";
import { StartTaskReq, TaskPatchReq, TaskStart } from "../api/tasks.ts";
import { CreateThreadReq, PatchThreadReq, ThreadCreateReq, ThreadPatchReq, WRITES } from "../api/write.ts";
import { ENTITIES, ROUTES, SCHEMAS } from "../schemas.ts";

const legacyThread = {
  id: "th_legacy01",
  lane: "console:t:th_legacy01",
  kind: "general",
  domain: "work",
  title: "旧线程",
  matter_id: null,
  task_id: null,
  status: "open",
  pinned: false,
  created_at: 1_700_000_000_000,
  last_item_at: null,
};

const legacyTask = {
  id: "t1",
  origin_lane: "console:main",
  goal: "legacy task compatibility",
  status: "queued",
  repo: null,
  node: "local",
  agent: "claude",
  attempt: 1,
  turn: 0,
  quota_until: null,
  result: null,
  diff_blob: null,
  error: null,
  matter_id: null,
  started: null,
  ended: null,
  ts: 1_700_000_000_000,
};

const sampleProject = {
  id: "prj_demo01",
  name: "演示工程项目",
  domain: "work" as const,
  workspace_path: "/workspace/demo-app",
  node_id: "local",
  default_executor: "claude",
  feishu_chat_ids: ["oc_fake_proj_chat_1"],
  sort_order: 10,
  status: "active" as const,
  created_at: 1_700_000_000_000,
  updated_at: 1_700_000_001_000,
};

test("project entity, schemas, routes, and WRITES are registered for protocol-check", () => {
  assert.ok(ENTITY_NAMES.includes("project"));
  assert.ok(ENTITIES.includes("project"));
  assert.equal(SCHEMAS["entity.project"], ENTITY_DATA.project);
  assert.equal(ENTITY_DATA.project, Project);

  for (const [k, v] of Object.entries(projects)) {
    if (v instanceof z.ZodType) {
      assert.equal(SCHEMAS[`api.projects.${k}`], v, `api.projects.${k} registered`);
    }
  }

  for (const r of [
    "GET /api/v1/projects",
    "POST /api/v1/projects",
    "PATCH /api/v1/projects/:id",
    "POST /api/v1/projects/:id/archive",
  ]) {
    assert.ok(ROUTES.includes(r), `route registered: ${r}`);
  }

  assert.equal(WRITES["POST /api/v1/projects"]?.kind, "confirmed");
  assert.equal(WRITES["PATCH /api/v1/projects/:id"]?.kind, "optimistic");
  assert.equal(WRITES["POST /api/v1/projects/:id/archive"]?.kind, "optimistic");
});

test("Project schemas validate fields and reject invalid inputs", () => {
  const p = projects.Project.parse(sampleProject);
  assert.equal(p.id, "prj_demo01");
  assert.deepEqual(p.feishu_chat_ids, ["oc_fake_proj_chat_1"]);

  assert.equal(projects.CreateProjectReq.safeParse({ name: "  " }).success, false);
  assert.equal(projects.CreateProjectReq.safeParse({ name: "核心底座", domain: "work" }).success, true);
  assert.equal(projects.CreateProjectReq.safeParse({ name: "无效域", domain: "owner" }).success, false);
  assert.equal(projects.PatchProjectReq.safeParse({ status: "archived", sort_order: 2 }).success, true);
  assert.equal(projects.PatchProjectReq.safeParse({ workspace_path: null, node_id: null, default_executor: null }).success, true);
  assert.equal(projects.ProjectsRes.parse({ seq: 5, projects: [p] }).projects.length, 1);
});

test("Thread, Task, BootstrapRes, and write requests remain backward compatible while accepting optional project_id", () => {
  assert.equal(Thread.parse(legacyThread).project_id, undefined);
  assert.equal(Thread.parse({ ...legacyThread, project_id: "prj_demo01" }).project_id, "prj_demo01");
  assert.equal(Thread.parse({ ...legacyThread, project_id: null }).project_id, null);

  assert.equal(Task.parse(legacyTask).project_id, undefined);
  assert.equal(Task.parse({ ...legacyTask, project_id: "prj_demo01" }).project_id, "prj_demo01");
  assert.equal(Task.parse({ ...legacyTask, project_id: null }).project_id, null);

  assert.equal(CreateThreadReq, ThreadCreateReq);
  assert.equal(PatchThreadReq, ThreadPatchReq);
  assert.equal(StartTaskReq, TaskStart);

  assert.equal(ThreadCreateReq.parse({ title: "讨论", project_id: "prj_demo01" }).project_id, "prj_demo01");
  assert.equal(ThreadPatchReq.parse({ project_id: null }).project_id, null);
  assert.equal(TaskStart.parse({ goal: "补单测", project_id: "prj_demo01" }).project_id, "prj_demo01");
  assert.equal(TaskPatchReq.parse({ project_id: "prj_demo01" }).project_id, "prj_demo01");

  // Legacy BootstrapRes without projects still parses, and with projects parses cleanly
  assert.equal(
    BootstrapRes.parse({ seq: 1, threads: [], timelines: {}, runs: [], approvals: [], tasks: [], devices: [] }).projects,
    undefined,
  );
  assert.equal(
    BootstrapRes.parse({
      seq: 2,
      threads: [],
      timelines: {},
      runs: [],
      approvals: [],
      tasks: [],
      devices: [],
      projects: [sampleProject],
    }).projects?.[0]?.id,
    "prj_demo01",
  );
});
