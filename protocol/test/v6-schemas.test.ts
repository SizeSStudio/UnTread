// v0.27 (v6) additive protocol contract tests: registration, backward compatibility, and boundary validation.
import { test } from "node:test";
import assert from "node:assert/strict";
import { z } from "zod";
import { Matter, MatterBoardStage, Task, TaskDep } from "../api/entities.ts";
import * as rooms from "../api/rooms.ts";
import * as artifacts from "../api/artifacts.ts";
import * as search from "../api/search.ts";
import * as diagnostics from "../api/diagnostics.ts";
import * as tasks from "../api/tasks.ts";
import * as ledgers from "../api/ledgers.ts";
import * as itself from "../api/itself.ts";
import { WRITES } from "../api/write.ts";
import { ROUTES, SCHEMAS } from "../schemas.ts";

const SHA_A = "a".repeat(64);
const SHA_B = "b".repeat(64);

const legacyTask = {
  id: "t1",
  origin_lane: "console:main",
  goal: "verify backward compatibility",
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

const legacyMatter = {
  id: "12",
  title: "示例事项",
  domain: "work",
  lane: null,
  status: "active",
  close_condition: null,
  keys: ["demo"],
  parent_id: null,
  merged_into: null,
  paused_at: null,
  last_activity_at: 1_700_000_000_000,
  opened_at: 1_700_000_000_000,
  closed_at: null,
  reviewed_at: null,
};

test("every exported v0.27 schema and route is registered for protocol-check", () => {
  for (const [prefix, mod] of [
    ["api.rooms", rooms],
    ["api.artifacts", artifacts],
    ["api.search", search],
    ["api.diagnostics", diagnostics],
  ] as const) {
    let count = 0;
    for (const [k, v] of Object.entries(mod)) {
      if (v instanceof z.ZodType) {
        assert.equal(SCHEMAS[`${prefix}.${k}`], v, `${prefix}.${k}`);
        count++;
      }
    }
    assert.ok(count > 0, `${prefix} exports schemas`);
  }
  assert.equal(SCHEMAS["api.tasks.dep"], tasks.TaskDep);
  assert.equal(SCHEMAS["api.tasks.patch"], tasks.TaskPatchReq);
  assert.equal(SCHEMAS["api.tasks.watch"], tasks.TaskWatchReq);
  assert.equal(SCHEMAS["api.tasks.watch.res"], tasks.TaskWatchRes);
  assert.equal(SCHEMAS["api.ledgers.MatterStageReq"], ledgers.MatterStageReq);
  assert.equal(SCHEMAS["api.ledgers.MatterStageRes"], ledgers.MatterStageRes);
  assert.equal(SCHEMAS["api.itself.KbBoardRes"], itself.KbBoardRes);
  assert.equal(SCHEMAS["api.itself.KbClaimGovernanceReq"], itself.KbClaimGovernanceReq);
  assert.equal(SCHEMAS["api.itself.KbClaimGovernanceRes"], itself.KbClaimGovernanceRes);

  const expectedRoutes = [
    "GET /api/v1/rooms",
    "POST /api/v1/rooms",
    "GET /api/v1/rooms/:id",
    "PATCH /api/v1/rooms/:id",
    "POST /api/v1/rooms/:id/members",
    "DELETE /api/v1/rooms/:id/members/:agentId",
    "GET /api/v1/rooms/:id/messages",
    "POST /api/v1/rooms/:id/messages",
    "GET /api/v1/artifacts",
    "POST /api/v1/artifacts",
    "GET /api/v1/artifacts/:id",
    "PATCH /api/v1/artifacts/:id",
    "GET /api/v1/artifacts/:id/bundle",
    "GET /api/v1/search",
    "GET /api/v1/workspace/files",
    "GET /api/v1/workspace/file",
    "GET /api/v1/diagnostics/overview",
    "GET /api/v1/diagnostics/logs",
    "GET /api/v1/diagnostics/problems",
    "POST /api/v1/diagnostics/bundle",
    "POST /api/v1/mcp/test",
    "GET /api/v1/threads/:id/context",
    "POST /api/v1/threads/:id/compact",
    "PATCH /api/v1/tasks/:id",
    "POST /api/v1/tasks/:id/watch",
    "PATCH /api/v1/matters/:id/stage",
    "GET /api/v1/memory/kb-board",
    "POST /api/v1/memory/kb-claim-stage",
  ];
  for (const r of expectedRoutes) assert.ok(ROUTES.includes(r), `route registered: ${r}`);

  const expectedWrites = [
    "POST /api/v1/rooms",
    "PATCH /api/v1/rooms/:id",
    "POST /api/v1/rooms/:id/members",
    "DELETE /api/v1/rooms/:id/members/:agentId",
    "POST /api/v1/rooms/:id/messages",
    "POST /api/v1/artifacts",
    "PATCH /api/v1/artifacts/:id",
    "PATCH /api/v1/tasks/:id",
    "POST /api/v1/tasks/:id/watch",
    "PATCH /api/v1/matters/:id/stage",
    "POST /api/v1/memory/kb-claim-stage",
    "POST /api/v1/threads/:id/compact",
  ];
  for (const w of expectedWrites) assert.ok(WRITES[w], `write route in WRITES: ${w}`);
  // Read-only POST probes/exporters stay out of WRITES (no client_op_id)
  assert.equal(WRITES["POST /api/v1/mcp/test"], undefined);
  assert.equal(WRITES["POST /api/v1/diagnostics/bundle"], undefined);
});

test("rooms schemas: War Room lifecycle, participants, mentions, queue & steer", () => {
  const participant = rooms.RoomParticipant.parse({
    agent_id: "specialist:reviewer",
    kind: "specialist",
    label: "代码审校",
    specialist_id: "reviewer",
    last_seq: 4,
    status: "idle",
    joined_at: 1_700_000_000_000,
  });
  const room = rooms.Room.parse({
    id: "rm_abc123",
    title: "v0.27 升级作战室",
    goal: "落地协议与架构升级",
    matter_id: 12,
    repo: "/workspace/demo",
    node_id: "local",
    steward_id: "main",
    status: "active",
    wake_budget: 12,
    created_at: 1_700_000_000_000,
    updated_at: 1_700_000_001_000,
    participants: [participant],
  });
  assert.equal(room.participants.length, 1);

  const msg = rooms.RoomMessage.parse({
    id: "rmsg_1",
    room_id: room.id,
    seq: 1,
    author_kind: "owner",
    author_id: "owner",
    author_label: "我",
    kind: "steer",
    text: "@specialist:reviewer 请先看边界条件",
    mentions: ["specialist:reviewer"],
    reply_to_id: null,
    task_id: "t1",
    status: "working",
    meta_json: JSON.stringify({ mode: "steer" }),
    ts: 1_700_000_002_000,
  });
  assert.deepEqual(msg.mentions, ["specialist:reviewer"]);

  assert.equal(
    rooms.RoomMessageCreateReq.safeParse({
      text: "插话修正",
      mentions: ["specialist:reviewer"],
      mode: "steer",
      into_message_id: "rmsg_1",
    }).success,
    true,
  );
  assert.equal(rooms.RoomCreateReq.safeParse({ title: "   " }).success, false);
  assert.equal(rooms.RoomMemberAddReq.safeParse({ agent_id: "a", kind: "unknown", label: "x" }).success, false);
  assert.equal(rooms.RoomMessageCreateReq.safeParse({ text: "", mode: "queue" }).success, false);
  assert.equal(rooms.RoomDetailRes.parse({ seq: 5, room, messages: [msg] }).messages?.length, 1);
});

test("artifacts schemas: site, inline widget, file manifest & allow_network toggle", () => {
  const art = artifacts.Artifact.parse({
    id: "art_01",
    kind: "site",
    name: "sprint-dashboard",
    title: "Sprint Dashboard",
    version: 2,
    entry: "index.html",
    blob_sha: SHA_A,
    size: 4096,
    files: [
      { path: "index.html", size: 2048, mime: "text/html", blob_sha: SHA_A },
      { path: "chart.js", size: 2048, mime: "application/javascript", blob_sha: SHA_B },
    ],
    allow_network: true,
    thread_id: "th_demo",
    room_id: "rm_abc123",
    task_id: "t1",
    ts: 1_700_000_000_000,
  });
  assert.equal(art.files?.length, 2);
  assert.equal(art.allow_network, true);
  assert.equal(artifacts.ArtifactPatchReq.parse({ allow_network: false }).allow_network, false);
  assert.equal(artifacts.ArtifactCreateReq.safeParse({ kind: "widget", name: "kpi", html: "<div>42</div>" }).success, true);
  assert.equal(artifacts.Artifact.safeParse({ ...art, blob_sha: "not-a-sha" }).success, false);
  assert.equal(artifacts.Artifact.safeParse({ ...art, version: 0 }).success, false);
  const bundle = artifacts.ArtifactBundleRes.parse({
    artifact: art,
    entry: "index.html",
    html: "<!doctype html><h1>ok</h1>",
    files: [{ path: "index.html", mime: "text/html", size: 26, data_b64: "PCFET0NUWVBFIGh0bWw+" }],
  });
  assert.equal(bundle.entry, "index.html");
});

test("search & workspace schemas: scopes, query coercion, and read slices", () => {
  const q = search.SearchQuery.parse({ q: "看板", scope: "rooms", limit: "25" });
  assert.equal(q.limit, 25);
  assert.equal(search.SearchQuery.safeParse({ q: "  " }).success, false);
  assert.equal(search.SearchQuery.safeParse({ q: "ok", scope: "invalid" }).success, false);
  const res = search.SearchRes.parse({
    q: "看板",
    scope: "all",
    hits: [{ kind: "matter", id: "12", title: "示例事项", snippet: "看板阶段", ref: "matter:12", lane: null, ts: 1 }],
    total: 1,
    truncated: false,
  });
  assert.equal(res.hits.length, 1);

  const list = search.WorkspaceListRes.parse({
    root: "agent_home",
    path: "notes",
    entries: [{ name: "plan.md", path: "notes/plan.md", kind: "file", size: 120, mtime: 1_700_000_000_000 }],
  });
  assert.equal(list.entries[0]!.kind, "file");
  const readQ = search.WorkspaceReadQuery.parse({ path: "notes/plan.md", line: "10", max_bytes: "8192" });
  assert.equal(readQ.line, 10);
  assert.equal(readQ.max_bytes, 8192);
  assert.equal(search.WorkspaceReadQuery.safeParse({ path: "" }).success, false);
});

test("diagnostics, MCP test & thread context compaction schemas", () => {
  const lq = diagnostics.DiagnosticsLogsQuery.parse({ level: "warn", source: "proxy", limit: "50", before_id: "100" });
  assert.equal(lq.limit, 50);
  assert.equal(lq.before_id, 100);
  assert.equal(diagnostics.DiagnosticsLogsQuery.safeParse({ level: "fatal" }).success, false);

  const overview = diagnostics.DiagnosticsOverviewRes.parse({
    version: "0.27.0",
    db_version: 6,
    uptime_ms: 120_000,
    db_bytes: 1_048_576,
    log_errors_24h: 0,
    problem_count: 1,
    backups: [{ name: "pre-migrate-v5-1700000000000.db", bytes: 512_000, mtime: 1_700_000_000_000, schema_version: 5 }],
    problems: [{ id: "p1", severity: "warn", category: "pulse", title: "Event loop stall", detail: "2.4s block", count: 1 }],
  });
  assert.equal(overview.db_version, 6);

  assert.equal(
    diagnostics.DiagnosticsBundleRes.safeParse({
      ok: true, filename: "diag.json", generated_at: 1, size: 10, redacted: false,
    }).success,
    false,
    "diagnostics bundles must always declare redacted: true",
  );
  assert.equal(
    diagnostics.McpTestRes.parse({
      ok: true, server_id: "docs", tool_count: 2, tools: ["read_doc", "search_doc"], latency_ms: 145, stage: "tools/list",
    }).tool_count,
    2,
  );
  assert.equal(
    diagnostics.ContextUsageRes.parse({
      lane: "console:main", used: 18_000, window: 64_000, pct: 28.1, compacting: false, source: "pi",
    }).compacting,
    false,
  );
  assert.equal(
    diagnostics.ContextUsageRes.safeParse({
      lane: "console:main", used: 100, window: 100, pct: 120, compacting: false, source: "pi",
    }).success,
    false,
  );
  assert.equal(diagnostics.CompactReq.safeParse({ instructions: "保留决定与待办", keep_recent: 8 }).success, true);
  assert.equal(diagnostics.CompactRes.parse({ ok: true, lane: "console:main", before_tokens: 50000, after_tokens: 12000 }).ok, true);
});

test("additive extensions on Task, Matter, TaskStart, MatterRegroupReq & KB governance stay backward compatible", () => {
  // Legacy payloads without any v6 fields still parse identically
  assert.equal(Task.parse(legacyTask).parent_id, undefined);
  assert.equal(Matter.parse(legacyMatter).board_stage, undefined);

  // Extended Task with DAG, room_id, review_state, watch_json
  const dep = TaskDep.parse({ task_id: "t0", require_done: false });
  const richTask = Task.parse({
    ...legacyTask,
    parent_id: "t0",
    depends_on: [dep],
    base_branch: "feat/eta-inspired-upgrade",
    room_id: "rm_abc123",
    review_state: "in_review",
    watch_json: JSON.stringify({ enabled: true, on_pr_ci: true }),
  });
  assert.equal(richTask.depends_on?.[0]?.require_done, false);

  // Extended TaskStart + TaskPatchReq + TaskWatchReq
  assert.equal(
    tasks.TaskStart.safeParse({
      goal: "子任务实现",
      parent_id: "t0",
      depends_on: [{ task_id: "t0", require_done: true }],
      base_branch: "main",
      room_id: "rm_abc123",
      specialist_id: "compliance-auditor",
    }).success,
    true,
  );
  assert.equal(
    tasks.TaskPatchReq.safeParse({
      review_state: "changes_requested",
      comment: "补齐单测",
      wake_worker: true,
    }).success,
    true,
  );
  assert.equal(tasks.TaskWatchReq.safeParse({ enabled: true, on_pr_ci: true, interval_sec: 120 }).success, true);

  // Extended Matter + MatterRegroupReq + MatterStageReq
  assert.equal(MatterBoardStage.safeParse("review").success, true);
  assert.equal(MatterBoardStage.safeParse("invalid_col").success, false);
  assert.equal(Matter.parse({ ...legacyMatter, board_stage: "waiting" }).board_stage, "waiting");
  assert.equal(ledgers.MatterRegroupReq.safeParse({ op: "status", status: "active", board_stage: "review" }).success, true);
  assert.equal(ledgers.MatterRegroupReq.safeParse({ op: "rename", title: "新名字" }).success, true);
  assert.equal(ledgers.MatterStageReq.safeParse({ board_stage: "triage", why: "看板分拣" }).success, true);
  assert.equal(ledgers.MatterStageReq.safeParse({ board_stage: null }).success, true);

  // KB Claim Governance Board
  const board = itself.KbBoardRes.parse({
    seq: 10,
    connected: true,
    stages: ["inbox", "active", "disputed", "verified", "superseded", "rejected", "archived"],
    claims: [
      {
        claim_id: "cl_1",
        entity_id: "ent:repo:untread",
        topic: "schema",
        text: "Every table ends with STRICT",
        kb_status: "active",
        stage: "verified",
        note: "enforced by db.test.ts",
      },
    ],
    counts: { verified: 1 },
  });
  assert.equal(board.claims[0]!.stage, "verified");
  assert.equal(
    itself.KbClaimGovernanceReq.safeParse({ claim_id: "cl_1", stage: "disputed", note: "需要复核" }).success,
    true,
  );
  assert.equal(itself.KbClaimGovernanceReq.safeParse({ claim_id: "cl_1", stage: "bogus" }).success, false);
});
