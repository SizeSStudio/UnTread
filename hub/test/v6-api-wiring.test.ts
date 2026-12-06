// Comprehensive integration tests for v0.27 Hub API wiring, HTML Artifacts & Widgets,
// War Room routes, Global Search, Read-Only Workspace File Browser, Diagnostics & MCP Test,
// Context Compaction, Task DAG/Patch/Watch/Specialist routes, Matter Stage, and KB Governance.
import { describe, it } from "node:test";
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  ArtifactBundleRes,
  ArtifactRes,
  ArtifactsRes,
} from "../../protocol/api/artifacts.ts";
import {
  CompactRes,
  ContextUsageRes,
  DiagnosticsBundleRes,
  DiagnosticsLogsRes,
  DiagnosticsOverviewRes,
  DiagnosticsProblemsRes,
  McpTestRes,
} from "../../protocol/api/diagnostics.ts";
import { Task, Matter } from "../../protocol/api/entities.ts";
import { KbBoardRes, KbClaimGovernanceRes } from "../../protocol/api/itself.ts";
import { MatterStageRes } from "../../protocol/api/ledgers.ts";
import {
  RoomDetailRes,
  RoomMemberRemoveRes,
  RoomMemberRes,
  RoomMessageCreateRes,
  RoomMessagesRes,
  RoomRes,
  RoomsRes,
} from "../../protocol/api/rooms.ts";
import {
  SearchRes,
  WorkspaceListRes,
  WorkspaceReadRes,
} from "../../protocol/api/search.ts";
import { TaskWatchRes } from "../../protocol/api/tasks.ts";
import type { Req } from "../../protocol/frames.ts";
import { createApi, type DispatchCaller } from "../src/api/index.ts";
import { ArtifactService } from "../src/artifacts/service.ts";
import { registerArtifactTools, setArtifactRuntime } from "../src/artifacts/widget.ts";
import { useConfigDir } from "../src/config/load.ts";
import { openDb } from "../src/db/db.ts";
import { LATEST } from "../src/db/migrate.ts";
import { startDiagnostics } from "../src/diagnostics/index.ts";
import { home } from "../src/home.ts";
import { boot } from "../src/main.ts";
import { RoomService } from "../src/rooms/service.ts";
import type { Runner } from "../src/runner/types.ts";
import { TaskEngine } from "../src/tasks/engine.ts";
import { NodeRegistry } from "../src/tasks/nodes.ts";
import { callTool, toolNamed, toolsFor, type KbNodeTransport, type ToolCtx } from "../src/tools/registry.ts";

const CLIENT: DispatchCaller = { device_id: "dev_v6_test", role: "client" };
const NODE_CALLER: DispatchCaller = { device_id: "local", role: "node" };

let opSeq = 0;
function opId(prefix = "op"): string {
  opSeq += 1;
  return `${prefix}_${Date.now().toString(36)}_${opSeq}`;
}

function req(
  method: Req["method"],
  path: string,
  opts: { body?: unknown; query?: Record<string, string>; client_op_id?: string } = {},
): Req {
  return {
    t: "req",
    id: opSeq + 1,
    method,
    path,
    ...(opts.query ? { query: opts.query } : {}),
    ...(opts.body !== undefined ? { body: opts.body } : {}),
    ...(opts.client_op_id ? { client_op_id: opts.client_op_id } : {}),
  };
}

function makeTempEnv() {
  const root = mkdtempSync(join(tmpdir(), "ut-v6-api-"));
  const h = home(root);
  mkdirSync(join(root, "db"), { recursive: true });
  mkdirSync(h.blobs, { recursive: true });
  mkdirSync(h.config, { recursive: true });
  mkdirSync(h.agentHome, { recursive: true });
  mkdirSync(h.staging, { recursive: true });
  mkdirSync(h.logs, { recursive: true });
  const db = openDb(h.db);
  return {
    root,
    h,
    db,
    cleanup() {
      db.close();
      rmSync(root, { recursive: true, force: true });
    },
  };
}

describe("v0.27 Artifacts, Widgets & Tools", () => {
  it("validates paths, versions artifacts by name/scope, toggles allow_network, and serves staged bundles", async () => {
    const env = makeTempEnv();
    try {
      const artifacts = new ArtifactService({ db: env.db, blobs: env.h.blobs });
      const api = createApi({ db: env.db, blobs: env.h.blobs, home: env.h, hubSha: () => "testsha", artifacts });

      // Publish v1 multi-file site (allow_network defaults to true)
      const r1 = await api.dispatch(
        req("POST", "/api/v1/artifacts", {
          client_op_id: opId("art"),
          body: {
            kind: "site",
            name: "q4-report",
            title: "Q4 经营复盘",
            entry: "index.html",
            files: [
              { path: "index.html", content: "<html><body><h1>Q4 v1</h1><script src='app.js'></script></body></html>" },
              { path: "app.js", content: "console.log('v1');" },
            ],
            thread_id: "th_1",
          },
        }),
        CLIENT,
      );
      assert.equal(r1.status, 200);
      const art1 = ArtifactRes.parse(r1.body).artifact;
      assert.equal(art1.version, 1);
      assert.equal(art1.allow_network, true);
      assert.equal(art1.files?.length, 2);

      // Publish v2 with same name & scope -> auto-increments version to 2
      const r2 = await api.dispatch(
        req("POST", "/api/v1/artifacts", {
          client_op_id: opId("art"),
          body: {
            kind: "site",
            name: "q4-report",
            title: "Q4 经营复盘 v2",
            html: "<html><body><h1>Q4 v2</h1></body></html>",
            thread_id: "th_1",
          },
        }),
        CLIENT,
      );
      assert.equal(r2.status, 200);
      const art2 = ArtifactRes.parse(r2.body).artifact;
      assert.equal(art2.version, 2);
      assert.equal(art2.allow_network, true);

      // Reject path traversal before storing anything
      const badPath = await api.dispatch(
        req("POST", "/api/v1/artifacts", {
          client_op_id: opId("art"),
          body: {
            kind: "site",
            name: "bad-site",
            files: [{ path: "../escape.html", content: "<h1>bad</h1>" }],
          },
        }),
        CLIENT,
      );
      assert.equal(badPath.status, 400);

      // List artifacts filtered by name
      const listed = await api.dispatch(
        req("GET", "/api/v1/artifacts", { query: { name: "q4-report" } }),
        CLIENT,
      );
      assert.equal(listed.status, 200);
      const listBody = ArtifactsRes.parse(listed.body);
      assert.equal(listBody.artifacts.length, 2);
      assert.equal(listBody.artifacts[0]!.version, 2);

      // GET /api/v1/artifacts/:id
      const single = await api.dispatch(req("GET", `/api/v1/artifacts/${art1.id}`), CLIENT);
      assert.equal(single.status, 200);
      assert.equal(ArtifactRes.parse(single.body).artifact.id, art1.id);

      // PATCH allow_network -> false (offline sandbox toggle)
      const patched = await api.dispatch(
        req("PATCH", `/api/v1/artifacts/${art1.id}`, {
          client_op_id: opId("art"),
          body: { allow_network: false, title: "Q4 离线版" },
        }),
        CLIENT,
      );
      assert.equal(patched.status, 200);
      const updated = ArtifactRes.parse(patched.body).artifact;
      assert.equal(updated.allow_network, false);
      assert.equal(updated.title, "Q4 离线版");

      // GET /api/v1/artifacts/:id/bundle -> base64 files + html + offline CSP
      const bundleRes = await api.dispatch(req("GET", `/api/v1/artifacts/${art1.id}/bundle`), CLIENT);
      assert.equal(bundleRes.status, 200);
      const bundle = ArtifactBundleRes.parse(bundleRes.body);
      assert.equal(bundle.files.length, 2);
      assert.ok(bundle.html?.includes("Q4 v1"));
      assert.ok(bundle.csp?.includes("connect-src 'none'"));
      const appFile = bundle.files.find((f) => f.path === "app.js");
      assert.equal(Buffer.from(appFile!.data_b64, "base64").toString("utf8"), "console.log('v1');");

      // Node role is strictly 403 on /api/v1/artifacts
      const nodeBlocked = await api.dispatch(req("GET", "/api/v1/artifacts"), NODE_CALLER);
      assert.equal(nodeBlocked.status, 403);
    } finally {
      env.cleanup();
    }
  });

  it("registers visualize_guidelines, render_widget, and publish_artifact tools with strict column gating (never others)", async () => {
    const env = makeTempEnv();
    try {
      const artifacts = new ArtifactService({ db: env.db, blobs: env.h.blobs });
      setArtifactRuntime(artifacts);
      registerArtifactTools();

      for (const name of ["visualize_guidelines", "render_widget", "publish_artifact"]) {
        assert.ok(toolNamed(name), `${name} must be registered`);
        assert.equal(toolsFor("typed").some((t) => t.name === name), true, `typed sees ${name}`);
        assert.equal(toolsFor("system").some((t) => t.name === name), true, `system sees ${name}`);
        assert.equal(toolsFor("others").some((t) => t.name === name), false, `others must NEVER see ${name}`);
      }

      env.db.run(
        "INSERT INTO threads(id, lane, kind, domain, title, created_at, last_item_at) VALUES ('th_w', 'console:t:th_w', 'general', 'work', 'Widget Thread', ?, ?)",
        Date.now(),
        Date.now(),
      );
      env.db.run(
        "INSERT INTO runs(id, lane, status, started) VALUES ('r_w1', 'console:t:th_w', 'running', ?)",
        Date.now(),
      );

      const ctx: ToolCtx = {
        db: env.db,
        h: env.h,
        run_id: "r_w1",
        lane: "console:t:th_w",
        src: "owner@client",
        col: "typed",
        turn: { channel: "client", surface: "console:chat", lane: "console:t:th_w" },
        replies: 0,
      };

      const guide = await callTool(toolNamed("visualize_guidelines")!, { modules: ["chart", "diagram"] }, ctx);
      assert.match(guide, /--color-series-1/);
      assert.match(guide, /sendPrompt/);

      const widgetOut = await callTool(
        toolNamed("render_widget")!,
        {
          title: "延迟分布",
          html: "<style>.k{color:var(--color-text-primary)}</style><div class='k'>P95: 42ms</div>",
        },
        ctx,
      );
      assert.match(widgetOut, /artifact_id=art_/);
      assert.match(widgetOut, /```ut-widget/);

      const siteOut = await callTool(
        toolNamed("publish_artifact")!,
        {
          name: "arch-site",
          title: "架构总览",
          files: [{ path: "index.html", content: "<h1>Architecture</h1>" }],
        },
        ctx,
      );
      const parsedSite = JSON.parse(siteOut) as { ok: boolean; artifact_id: string; version: number };
      assert.equal(parsedSite.ok, true);
      assert.equal(parsedSite.version, 1);

      // Verify both persisted in DB and emitted widget run_items
      const list = artifacts.list({ thread_id: "th_w" });
      assert.equal(list.length, 2);
      const widgetItems = env.db.all("SELECT * FROM run_items WHERE lane = 'console:t:th_w' AND kind = 'widget'");
      assert.equal(widgetItems.length, 2);

      // Verify `others` column cannot execute any of them
      const otherCtx: ToolCtx = { ...ctx, col: "others", src: "other@feishu:chat" };
      const refused = await callTool(toolNamed("render_widget")!, { title: "x", html: "<p>x</p>" }, otherCtx);
      assert.match(refused, /^error:/);
    } finally {
      setArtifactRuntime(undefined);
      env.cleanup();
    }
  });
});

describe("v0.27 War Rooms, Task DAG/Watch/Specialist, Matter Stage & KB Governance APIs", () => {
  it("supports full War Room CRUD, member management, message posting, wake routing, and client_op_id replay", async () => {
    const env = makeTempEnv();
    try {
      const wokenLog: string[] = [];
      const rooms = new RoomService({
        db: env.db,
        onWakeParticipant: async (ctx) => {
          wokenLog.push(`${ctx.room.id}:${ctx.participant.agent_id}`);
          return { text: `ACK by ${ctx.participant.label}` };
        },
      });
      const api = createApi({ db: env.db, blobs: env.h.blobs, home: env.h, hubSha: () => "sha", rooms });

      // POST /api/v1/rooms
      const createOp = opId("rm_create");
      const created = await api.dispatch(
        req("POST", "/api/v1/rooms", {
          client_op_id: createOp,
          body: {
            title: "发布作战室",
            goal: "完成 v0.27 验收",
            steward_id: "main",
            participants: [
              { agent_id: "main", kind: "main", label: "主助手" },
              { agent_id: "specialist:reviewer", kind: "specialist", label: "代码审查", specialist_id: "reviewer" },
            ],
          },
        }),
        CLIENT,
      );
      assert.equal(created.status, 200);
      const room = RoomRes.parse(created.body).room;
      assert.equal(room.title, "发布作战室");
      assert.equal(room.participants.length, 2);

      // Idempotent replay with same client_op_id returns identical room without duplicating
      const replay = await api.dispatch(
        req("POST", "/api/v1/rooms", {
          client_op_id: createOp,
          body: {
            title: "发布作战室",
            goal: "完成 v0.27 验收",
            steward_id: "main",
            participants: [
              { agent_id: "main", kind: "main", label: "主助手" },
              { agent_id: "specialist:reviewer", kind: "specialist", label: "代码审查", specialist_id: "reviewer" },
            ],
          },
        }),
        CLIENT,
      );
      assert.equal(replay.status, 200);
      assert.equal(RoomRes.parse(replay.body).room.id, room.id);

      // GET /api/v1/rooms
      const listed = await api.dispatch(req("GET", "/api/v1/rooms"), CLIENT);
      assert.equal(listed.status, 200);
      assert.equal(RoomsRes.parse(listed.body).rooms.length, 1);

      // PATCH /api/v1/rooms/:id
      const patched = await api.dispatch(
        req("PATCH", `/api/v1/rooms/${room.id}`, {
          client_op_id: opId("rm_patch"),
          body: { wake_budget: 8 },
        }),
        CLIENT,
      );
      assert.equal(patched.status, 200);
      assert.equal(RoomRes.parse(patched.body).room.wake_budget, 8);

      // POST /api/v1/rooms/:id/members
      const added = await api.dispatch(
        req("POST", `/api/v1/rooms/${room.id}/members`, {
          client_op_id: opId("rm_add"),
          body: { agent_id: "node:local:claude", kind: "node_agent", label: "Claude Worker", node_id: "local", agent_type: "claude" },
        }),
        CLIENT,
      );
      assert.equal(added.status, 200);
      assert.equal(RoomMemberRes.parse(added.body).room.participants.length, 3);

      // POST /api/v1/rooms/:id/messages with @mention
      const posted = await api.dispatch(
        req("POST", `/api/v1/rooms/${room.id}/messages`, {
          client_op_id: opId("rm_msg"),
          body: { text: "请 @代码审查 检查一下接口", mentions: ["specialist:reviewer"] },
        }),
        CLIENT,
      );
      assert.equal(posted.status, 200);
      const postRes = RoomMessageCreateRes.parse(posted.body);
      assert.deepEqual(postRes.woken, ["specialist:reviewer"]);

      await rooms.idle();
      assert.ok(wokenLog.includes(`${room.id}:specialist:reviewer`));

      // GET /api/v1/rooms/:id and GET /api/v1/rooms/:id/messages
      const detail = await api.dispatch(req("GET", `/api/v1/rooms/${room.id}`), CLIENT);
      assert.equal(detail.status, 200);
      const detailBody = RoomDetailRes.parse(detail.body);
      assert.ok((detailBody.messages?.length ?? 0) >= 2);

      const msgs = await api.dispatch(req("GET", `/api/v1/rooms/${room.id}/messages`, { query: { after_seq: "1" } }), CLIENT);
      assert.equal(msgs.status, 200);
      const msgsBody = RoomMessagesRes.parse(msgs.body);
      assert.ok(msgsBody.messages.some((m) => m.text.includes("ACK by 代码审查")));

      // DELETE /api/v1/rooms/:id/members/:agentId
      const removed = await api.dispatch(
        req("DELETE", `/api/v1/rooms/${room.id}/members/node:local:claude`, {
          client_op_id: opId("rm_del"),
        }),
        CLIENT,
      );
      assert.equal(removed.status, 200);
      const remBody = RoomMemberRemoveRes.parse(removed.body);
      assert.equal(remBody.removed, "node:local:claude");
      assert.equal(remBody.room.participants.length, 2);
    } finally {
      env.cleanup();
    }
  });

  it("supports Task DAG creation, specialist_id resolution, PATCH /api/v1/tasks/:id (with cycle guard), POST /api/v1/tasks/:id/watch, Matter stage, and KB governance", async () => {
    const env = makeTempEnv();
    try {
      // Seed a work-domain specialist in config/specialists.yaml
      writeFileSync(
        join(env.h.config, "specialists.yaml"),
        [
          "specialists:",
          "  - id: sec-auditor",
          "    name: 安全审计师",
          "    description: 只读代码与安全审计",
          "    instructions: 逐行审查权限与边界，禁止修改仓库。",
          "    domain: work",
          "    readonly: true",
          "    agent: claude",
          "    enabled: true",
          "",
        ].join("\n"),
      );
      useConfigDir(env.h.config);

      const nodes = new NodeRegistry({ db: env.db, hubSha: () => "sha", tools: () => [] });
      const tasks = new TaskEngine({ db: env.db, h: env.h, nodes });

      const mockKb: KbNodeTransport = {
        kbNode: () => ({
          deviceId: "local",
          kb: {
            version: "1.0.0",
            ready: true,
            artifacts: 3,
            entities: 1,
            claims: 2,
            lastIngestAt: new Date().toISOString(),
            tools: ["kb_claims"],
          },
        }),
        async request(_dev, _method, _path, _body) {
          return {
            status: 200,
            body: {
              ok: true,
              hitCount: 2,
              returnedTokens: 40,
              fullDocsTokens: 40,
              scope: "owner",
              latencyMs: 2,
              text: "",
              rows: [
                { id: "cl_1", entity_id: "ent:repo:ut", topic: "架构边界", text: "Room 严格限制在工作域", status: "active", doc_date: "2026-12-01" },
                { id: "cl_2", entity_id: "ent:repo:ut", topic: "网络开关", text: "HTML 产物默认允许出网", status: "disputed", doc_date: "2026-12-02" },
              ],
            },
          };
        },
      };

      const api = createApi({
        db: env.db,
        blobs: env.h.blobs,
        home: env.h,
        hubSha: () => "sha",
        tasks,
        kbNodes: mockKb,
      });

      // 1) POST /api/v1/tasks with specialist_id
      const t1Res = await api.dispatch(
        req("POST", "/api/v1/tasks", {
          client_op_id: opId("tk"),
          body: { goal: "安全基线审查", specialist_id: "sec-auditor", base_branch: "main" },
        }),
        CLIENT,
      );
      assert.equal(t1Res.status, 200);
      const t1 = Task.parse((t1Res.body as { task: unknown }).task);
      assert.equal(t1.agent, "claude");
      assert.equal(t1.base_branch, "main");
      assert.equal(env.db.kvGet(`task.permission:${t1.id}`), "strict");

      // 2) POST /api/v1/tasks with parent_id + depends_on
      const t2Res = await api.dispatch(
        req("POST", "/api/v1/tasks", {
          client_op_id: opId("tk"),
          body: {
            goal: "按审查结果修复",
            depends_on: [{ task_id: t1.id, require_done: false }],
          },
        }),
        CLIENT,
      );
      assert.equal(t2Res.status, 200);
      const t2 = Task.parse((t2Res.body as { task: unknown }).task);
      assert.deepEqual(t2.depends_on, [{ task_id: t1.id, require_done: false }]);

      // 3) PATCH /api/v1/tasks/:id (review_state + comment)
      const patchRes = await api.dispatch(
        req("PATCH", `/api/v1/tasks/${t1.id}`, {
          client_op_id: opId("tk_p"),
          body: { review_state: "in_review", comment: "初稿完成，等待复核", wake_worker: false },
        }),
        CLIENT,
      );
      assert.equal(patchRes.status, 200);
      const t1After = Task.parse((patchRes.body as { task: unknown }).task);
      assert.equal(t1After.review_state, "in_review");

      // Cycle detection returns 400
      const cycleRes = await api.dispatch(
        req("PATCH", `/api/v1/tasks/${t1.id}`, {
          client_op_id: opId("tk_cyc"),
          body: { depends_on: [{ task_id: t2.id, require_done: true }] },
        }),
        CLIENT,
      );
      assert.equal(cycleRes.status, 400);

      // 4) POST /api/v1/tasks/:id/watch enable & disable
      const watchOn = await api.dispatch(
        req("POST", `/api/v1/tasks/${t1.id}/watch`, {
          client_op_id: opId("tk_w1"),
          body: { enabled: true, on_pr_ci: true, interval_sec: 60, note: "等待 CI" },
        }),
        CLIENT,
      );
      assert.equal(watchOn.status, 200);
      const wOnBody = TaskWatchRes.parse(watchOn.body);
      assert.equal(wOnBody.watching, true);
      assert.ok(wOnBody.task.watch_json?.includes('"active":true'));

      const watchOff = await api.dispatch(
        req("POST", `/api/v1/tasks/${t1.id}/watch`, {
          client_op_id: opId("tk_w2"),
          body: { enabled: false },
        }),
        CLIENT,
      );
      assert.equal(watchOff.status, 200);
      const wOffBody = TaskWatchRes.parse(watchOff.body);
      assert.equal(wOffBody.watching, false);
      assert.ok(wOffBody.task.watch_json?.includes('"active":false'));

      // 5) PATCH /api/v1/matters/:id/stage & matterView().board_stage
      const now = Date.now();
      const mid = Number(
        env.db.run(
          "INSERT INTO matters(title, domain, status, opened_at, last_activity_at) VALUES ('发布准备', 'work', 'active', ?, ?)",
          now,
          now,
        ).lastInsertRowid,
      );

      const stageRes = await api.dispatch(
        req("PATCH", `/api/v1/matters/${mid}/stage`, {
          client_op_id: opId("mt_st"),
          body: { board_stage: "review", why: "进入验收" },
        }),
        CLIENT,
      );
      assert.equal(stageRes.status, 200);
      const staged = MatterStageRes.parse(stageRes.body);
      assert.equal(staged.matter.board_stage, "review");

      const stagePaused = await api.dispatch(
        req("PATCH", `/api/v1/matters/${mid}/stage`, {
          client_op_id: opId("mt_st2"),
          body: { board_stage: "paused" },
        }),
        CLIENT,
      );
      assert.equal(stagePaused.status, 200);
      const pausedMatter = Matter.parse((stagePaused.body as { matter: unknown }).matter);
      assert.equal(pausedMatter.board_stage, "paused");
      assert.equal(pausedMatter.status, "paused");

      // 6) KB Claim Governance Board: GET /api/v1/memory/kb-board & POST /api/v1/memory/kb-claim-stage
      const board1 = await api.dispatch(req("GET", "/api/v1/memory/kb-board"), CLIENT);
      assert.equal(board1.status, 200);
      const b1 = KbBoardRes.parse(board1.body);
      assert.equal(b1.connected, true);
      assert.equal(b1.claims.length, 2);
      assert.equal(b1.counts.active, 1);
      assert.equal(b1.counts.disputed, 1);

      const moveClaim = await api.dispatch(
        req("POST", "/api/v1/memory/kb-claim-stage", {
          client_op_id: opId("kb_gov"),
          body: { claim_id: "cl_2", entity_id: "ent:repo:ut", stage: "verified", note: "已人工确认默认出网" },
        }),
        CLIENT,
      );
      assert.equal(moveClaim.status, 200);
      const moved = KbClaimGovernanceRes.parse(moveClaim.body);
      assert.equal(moved.stage, "verified");
      assert.equal(moved.note, "已人工确认默认出网");

      const board2 = await api.dispatch(
        req("GET", "/api/v1/memory/kb-board", { query: { stage: "verified" } }),
        CLIENT,
      );
      assert.equal(board2.status, 200);
      const b2 = KbBoardRes.parse(board2.body);
      assert.equal(b2.claims.length, 1);
      assert.equal(b2.claims[0]!.claim_id, "cl_2");
      assert.equal(b2.claims[0]!.stage, "verified");
      assert.equal(b2.counts.verified, 1);
    } finally {
      useConfigDir(undefined);
      env.cleanup();
    }
  });
});

describe("v0.27 Global Search, Workspace File Browser, Diagnostics, MCP Test & Context Compaction", () => {
  it("searches across messages, pages, tasks, matters, and rooms via GET /api/v1/search", async () => {
    const env = makeTempEnv();
    try {
      const now = Date.now();
      // Seed thread + channel message + memory page + task + matter + room + room_message
      env.db.run(
        "INSERT INTO threads(id, lane, kind, domain, title, created_at, last_item_at) VALUES ('th_s1', 'console:t:th_s1', 'general', 'work', 'Alpha Thread', ?, ?)",
        now,
        now,
      );
      env.db.run(
        "INSERT INTO messages(id, surface, lane, ts, text) VALUES ('m_s1', 'console', 'console:t:th_s1', ?, 'phoenix deployment checklist verified')",
        now,
      );
      mkdirSync(join(env.h.agentHome, "projects"), { recursive: true });
      writeFileSync(join(env.h.agentHome, "projects", "phoenix.md"), "# Phoenix Rollout\n\nDetailed phoenix rollback plan.\n");
      env.db.run(
        "INSERT INTO tasks(id, goal, status, ts) VALUES ('t99', 'Verify phoenix metrics pipeline', 'running', ?)",
        now,
      );
      env.db.run(
        "INSERT INTO matters(title, domain, status, opened_at, last_activity_at) VALUES ('Phoenix Launch Readiness', 'work', 'active', ?, ?)",
        now,
        now,
      );
      const rooms = new RoomService({ db: env.db });
      const room = rooms.createRoom({ title: "Phoenix War Room", goal: "Coordinate phoenix launch" });
      rooms.recordDecision(room.id, { author_id: "main", author_label: "Main" }, "Approved phoenix canary at 10%");

      const api = createApi({ db: env.db, blobs: env.h.blobs, home: env.h, hubSha: () => "sha", rooms });

      const allRes = await api.dispatch(req("GET", "/api/v1/search", { query: { q: "phoenix", scope: "all", limit: "20" } }), CLIENT);
      assert.equal(allRes.status, 200);
      const parsed = SearchRes.parse(allRes.body);
      const kinds = new Set(parsed.hits.map((h) => h.kind));
      assert.ok(kinds.has("message"), "hits messages");
      assert.ok(kinds.has("page"), "hits memory pages");
      assert.ok(kinds.has("task"), "hits tasks");
      assert.ok(kinds.has("matter"), "hits matters");
      assert.ok(kinds.has("room"), "hits rooms");
      assert.ok(kinds.has("room_message"), "hits room messages");

      // Scoped search only returns requested entity family
      const pageOnly = await api.dispatch(req("GET", "/api/v1/search", { query: { q: "phoenix", scope: "pages" } }), CLIENT);
      assert.equal(pageOnly.status, 200);
      const pageHits = SearchRes.parse(pageOnly.body).hits;
      assert.equal(pageHits.length, 1);
      assert.equal(pageHits[0]!.ref, "page:projects/phoenix.md");
    } finally {
      env.cleanup();
    }
  });

  it("enforces canonical workspace boundaries, line windows, and rejects traversal, symlinks, secrets, binary & oversized files", async () => {
    const env = makeTempEnv();
    const wsDir = mkdtempSync(join(tmpdir(), "ut-ws-root-"));
    const outsideDir = mkdtempSync(join(tmpdir(), "ut-ws-out-"));
    try {
      mkdirSync(join(wsDir, "src"), { recursive: true });
      mkdirSync(join(wsDir, ".git"), { recursive: true });
      mkdirSync(join(wsDir, "node_modules", "pkg"), { recursive: true });
      writeFileSync(join(wsDir, ".git", "HEAD"), "ref: refs/heads/main\n");
      writeFileSync(join(wsDir, "node_modules", "pkg", "index.js"), "module.exports = 1;\n");
      writeFileSync(join(wsDir, ".env"), "API_KEY=super-secret-value\n");
      writeFileSync(join(wsDir, "secrets.env"), "TOKEN=top-secret\n");
      writeFileSync(join(wsDir, "src", "hello.ts"), Array.from({ length: 120 }, (_, i) => `export const line_${i + 1} = ${i + 1};`).join("\n"));
      writeFileSync(join(wsDir, "src", "bin.dat"), Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x00, 0x01, 0x02]));
      writeFileSync(join(wsDir, "src", "huge.txt"), "A".repeat(270 * 1024));
      writeFileSync(join(outsideDir, "escape.txt"), "outside-secret");
      symlinkSync(join(outsideDir, "escape.txt"), join(wsDir, "src", "link-out.txt"));

      const api = createApi({
        db: env.db,
        blobs: env.h.blobs,
        home: env.h,
        hubSha: () => "sha",
        workspaceRoots: () => [{ id: "repo", label: "Test Repo", path: wsDir }],
      });

      // List root hides .git, node_modules, .env, secrets.env
      const rootList = await api.dispatch(req("GET", "/api/v1/workspace/files", { query: { root: "repo" } }), CLIENT);
      assert.equal(rootList.status, 200);
      const listBody = WorkspaceListRes.parse(rootList.body);
      const names = listBody.entries.map((e) => e.name);
      assert.deepEqual(names, ["src"]);

      // Read file with line window
      const readOk = await api.dispatch(
        req("GET", "/api/v1/workspace/file", { query: { root: "repo", path: "src/hello.ts", line: "60" } }),
        CLIENT,
      );
      assert.equal(readOk.status, 200);
      const fileBody = WorkspaceReadRes.parse(readOk.body);
      assert.equal(fileBody.total_lines, 120);
      assert.equal(fileBody.start_line, 20);
      assert.equal(fileBody.truncated, true);
      assert.ok(fileBody.content.includes("export const line_60 = 60;"));

      // Traversal rejected (403)
      const trav = await api.dispatch(
        req("GET", "/api/v1/workspace/file", { query: { root: "repo", path: "../escape.txt" } }),
        CLIENT,
      );
      assert.equal(trav.status, 403);

      // Symlink escape rejected (403)
      const sym = await api.dispatch(
        req("GET", "/api/v1/workspace/file", { query: { root: "repo", path: "src/link-out.txt" } }),
        CLIENT,
      );
      assert.equal(sym.status, 403);

      // Sensitive files rejected (403)
      const envFile = await api.dispatch(
        req("GET", "/api/v1/workspace/file", { query: { root: "repo", path: ".env" } }),
        CLIENT,
      );
      assert.equal(envFile.status, 403);
      const secFile = await api.dispatch(
        req("GET", "/api/v1/workspace/file", { query: { root: "repo", path: "secrets.env" } }),
        CLIENT,
      );
      assert.equal(secFile.status, 403);

      // Binary rejected (415)
      const binFile = await api.dispatch(
        req("GET", "/api/v1/workspace/file", { query: { root: "repo", path: "src/bin.dat" } }),
        CLIENT,
      );
      assert.equal(binFile.status, 415);

      // > 256 KiB rejected (413)
      const hugeFile = await api.dispatch(
        req("GET", "/api/v1/workspace/file", { query: { root: "repo", path: "src/huge.txt" } }),
        CLIENT,
      );
      assert.equal(hugeFile.status, 413);
    } finally {
      rmSync(wsDir, { recursive: true, force: true });
      rmSync(outsideDir, { recursive: true, force: true });
      env.cleanup();
    }
  });

  it("serves diagnostics overview/logs/problems/bundle, MCP connectivity test, and thread context/compact routes", async () => {
    const env = makeTempEnv();
    const diag = startDiagnostics(env.root, { dbPath: env.h.db });
    try {
      // Seed diagnostic logs (with a fake bearer secret to verify scrubbing) and a thread
      diag.store.log({ level: "error", source: "feishu", message: "auth failed with Bearer topsecret_token_99999999" });
      diag.store.log({ level: "error", source: "feishu", message: "auth failed with Bearer another_token_88888888" });
      diag.store.log({ level: "warn", source: "mcp", message: "server latency spike 2400ms" });

      // Seed a fake backup archive in staging
      writeFileSync(join(env.h.staging, "ut-2026-12-05.tar.age"), "encrypted-placeholder");

      env.db.run(
        "INSERT INTO threads(id, lane, kind, domain, title, created_at, last_item_at) VALUES ('th_ctx', 'console:t:th_ctx', 'general', 'work', 'Ctx Thread', ?, ?)",
        Date.now(),
        Date.now(),
      );

      let compactCalledWith: { lane: string; instructions?: string } | undefined;
      const api = createApi({
        db: env.db,
        blobs: env.h.blobs,
        home: env.h,
        hubSha: () => "sha_v6",
        diagnostics: diag,
        startedAt: Date.now() - 5_000,
        version: "0.27.0-test",
        runs: {
          activeRun: () => undefined,
          stopLane: () => false,
          contextUsage: (lane) => ({ used: 32_000, window: 128_000, percent: 25, updatedAt: Date.now(), source: "pi" }),
          compactLane: async (lane, instructions) => {
            compactCalledWith = { lane, instructions };
            return {
              ok: true,
              compacted: true,
              tokensBefore: 32_000,
              tokensAfter: 8_400,
              summary: "已压缩早期上下文，保留最近讨论结论。",
              message: "压缩完成",
            };
          },
        },
        mcpTester: async (entry) => ({
          ok: true,
          server_id: entry.id,
          tool_count: 2,
          tools: ["read_issue", "search_code"],
          latency_ms: 42,
          stage: "done",
        }),
      });

      // 1) Diagnostics overview
      const ovRes = await api.dispatch(req("GET", "/api/v1/diagnostics/overview"), CLIENT);
      assert.equal(ovRes.status, 200);
      const ov = DiagnosticsOverviewRes.parse(ovRes.body);
      assert.equal(ov.version, "0.27.0-test");
      assert.equal(ov.db_version, LATEST);
      assert.equal(ov.log_errors_24h, 2);
      assert.ok(ov.backups.some((b) => b.name === "ut-2026-12-05.tar.age"));

      // 2) Diagnostics logs (verify secret scrubbed)
      const logsRes = await api.dispatch(
        req("GET", "/api/v1/diagnostics/logs", { query: { level: "error", source: "feishu" } }),
        CLIENT,
      );
      assert.equal(logsRes.status, 200);
      const logs = DiagnosticsLogsRes.parse(logsRes.body);
      assert.equal(logs.entries.length, 2);
      assert.ok(!logs.entries[0]!.message.includes("topsecret_token_99999999"));

      // 3) Diagnostics problems (grouped by fingerprint)
      const probRes = await api.dispatch(req("GET", "/api/v1/diagnostics/problems"), CLIENT);
      assert.equal(probRes.status, 200);
      const probs = DiagnosticsProblemsRes.parse(probRes.body);
      assert.equal(probs.error_count, 1);
      assert.equal(probs.warn_count, 1);

      // 4) Diagnostics bundle export (sanitized JSON)
      const bundleRes = await api.dispatch(
        req("POST", "/api/v1/diagnostics/bundle", { body: { include_logs: true, include_traces: true, hours: 24 } }),
        CLIENT,
      );
      assert.equal(bundleRes.status, 200);
      const bundle = DiagnosticsBundleRes.parse(bundleRes.body);
      assert.equal(bundle.ok, true);
      assert.equal(bundle.redacted, true);
      assert.ok(bundle.content && !bundle.content.includes("topsecret_token_99999999"));

      // 5) POST /api/v1/mcp/test (inline entry + missing server -> 404)
      const mcpOk = await api.dispatch(
        req("POST", "/api/v1/mcp/test", {
          body: { server_id: "demo-http", transport: "http", url: "https://example.test/mcp", timeout_ms: 5000 },
        }),
        CLIENT,
      );
      assert.equal(mcpOk.status, 200);
      const mcpBody = McpTestRes.parse(mcpOk.body);
      assert.equal(mcpBody.ok, true);
      assert.equal(mcpBody.tool_count, 2);
      assert.deepEqual(mcpBody.tools, ["read_issue", "search_code"]);

      const mcpMissing = await api.dispatch(
        req("POST", "/api/v1/mcp/test", { body: { server_id: "nonexistent-mcp" } }),
        CLIENT,
      );
      assert.equal(mcpMissing.status, 404);

      // 6) GET /api/v1/threads/:id/context
      const ctxRes = await api.dispatch(req("GET", "/api/v1/threads/th_ctx/context"), CLIENT);
      assert.equal(ctxRes.status, 200);
      const ctxBody = ContextUsageRes.parse(ctxRes.body);
      assert.equal(ctxBody.lane, "console:t:th_ctx");
      assert.equal(ctxBody.used, 32_000);
      assert.equal(ctxBody.window, 128_000);
      assert.equal(ctxBody.pct, 25);
      assert.equal(ctxBody.compacting, false);

      // 7) POST /api/v1/threads/:id/compact
      const cmpRes = await api.dispatch(
        req("POST", "/api/v1/threads/th_ctx/compact", {
          client_op_id: opId("cmp"),
          body: { instructions: "保留结论和待办" },
        }),
        CLIENT,
      );
      assert.equal(cmpRes.status, 200);
      const cmpBody = CompactRes.parse(cmpRes.body);
      assert.equal(cmpBody.ok, true);
      assert.equal(cmpBody.before_tokens, 32_000);
      assert.equal(cmpBody.after_tokens, 8_400);
      assert.deepEqual(compactCalledWith, { lane: "console:t:th_ctx", instructions: "保留结论和待办" });
    } finally {
      diag.close({ clean: true });
      env.cleanup();
    }
  });

  it("boots full Hub with diagnostics, rooms, artifacts, room/artifact tools, and clean shutdown", async () => {
    const dir = mkdtempSync(join(tmpdir(), "ut-v6-boot-"));
    const h = home(dir);
    const fakeRunner: Runner = {
      async run(o) {
        return {
          output: `echo:${o.input.slice(0, 40)}`,
          fullText: `echo:${o.input.slice(0, 40)}`,
          session_ref: "fake_sess",
          stop: "done",
          usage: { input: 10, output: 10, cacheRead: 0, cacheWrite: 0 },
          tools: [],
          undelivered: [],
        };
      },
      async steer() {
        return false;
      },
    };
    const prevSkipAgy = process.env.UT_SKIP_AGY_PROBE;
    process.env.UT_SKIP_AGY_PROBE = "1";
    const hub = await boot(h, { proxyPort: 0, runner: () => fakeRunner });
    try {
      assert.ok(hub.diagnostics);
      assert.ok(hub.rooms);
      assert.ok(hub.artifacts);
      assert.ok(toolNamed("room_mention"));
      assert.ok(toolNamed("room_decision"));
      assert.ok(toolNamed("room_escalate"));
      assert.ok(toolNamed("visualize_guidelines"));
      assert.ok(toolNamed("render_widget"));
      assert.ok(toolNamed("publish_artifact"));

      // Diagnostics overview works immediately after boot
      const ov = await hub.api.dispatch(req("GET", "/api/v1/diagnostics/overview"), CLIENT);
      assert.equal(ov.status, 200);
      assert.equal(DiagnosticsOverviewRes.parse(ov.body).db_version, LATEST);

      // Room participant wake through live main.ts wakeRoomParticipant
      const created = await hub.api.dispatch(
        req("POST", "/api/v1/rooms", {
          client_op_id: opId("boot_rm"),
          body: {
            title: "Boot Smoke Room",
            participants: [{ agent_id: "main", kind: "main", label: "主助手" }],
          },
        }),
        CLIENT,
      );
      assert.equal(created.status, 200);
      const roomId = RoomRes.parse(created.body).room.id;

      const sent = await hub.api.dispatch(
        req("POST", `/api/v1/rooms/${roomId}/messages`, {
          client_op_id: opId("boot_rm_msg"),
          body: { text: "测试作战室主助手响应" },
        }),
        CLIENT,
      );
      assert.equal(sent.status, 200);
      await hub.rooms.idle();

      const hist = await hub.api.dispatch(req("GET", `/api/v1/rooms/${roomId}/messages`), CLIENT);
      assert.equal(hist.status, 200);
      const msgs = RoomMessagesRes.parse(hist.body).messages;
      assert.ok(msgs.some((m) => m.author_id === "main" && m.status === "done" && m.text.startsWith("echo:")));
    } finally {
      await hub.close();
      if (prevSkipAgy === undefined) delete process.env.UT_SKIP_AGY_PROBE;
      else process.env.UT_SKIP_AGY_PROBE = prevSkipAgy;
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
