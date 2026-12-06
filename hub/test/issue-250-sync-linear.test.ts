// Regression tests for Issue #250:
// 1) War Room & Artifact real-time stream sync + Pump error reset frame
// 2) War Room crash recovery (RoomService.recover), steer=false fallback to queue, (room_id, client_op_id) idempotency
// 3) Dispatcher steer re-check, lane-locked non-blocking /compact + tries++, AgyAcpRunner compact/steer-drain/SIGKILL,
//    PiRunner HTTP-400 repair retry preserving attempt-1 steered ids
// 4) Write linearizability: thread message resend seq, proposal decide draft_version, setGroupMode/saveConfigText/rollbackTo
// Fictional data only.
import { test } from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import http from "node:http";
import { appendFileSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import "./helpers.ts";
import { tempHome } from "./helpers.ts";
import { until, w1dHome } from "./w1d-helpers.ts";
import { sse } from "./fake-llm.ts";
import type { Frame, Req } from "../../protocol/frames.ts";
import { ENTITY_DATA } from "../../protocol/api/entities.ts";
import { MessageRes, ThreadRes } from "../../protocol/api/write.ts";
import { RoomMessageCreateRes } from "../../protocol/api/rooms.ts";
import { openDb, type Db } from "../src/db/db.ts";
import { createApi, type Conn } from "../src/api/index.ts";
import { Pump } from "../src/api/pump.ts";
import { RoomService } from "../src/rooms/service.ts";
import { ArtifactService } from "../src/artifacts/service.ts";
import { Dispatcher } from "../src/dispatch.ts";
import { ingest } from "../src/inbox.ts";
import { AgyAcpRunner } from "../src/runner/agy-acp.ts";
import { PiRunner } from "../src/runner/pi.ts";
import { issueToken, revokeRun, startProxy } from "../src/proxy.ts";
import { loadAll, useConfigDir } from "../src/config/load.ts";
import { ensureConfigRepo } from "../src/config/seed.ts";
import { git } from "../src/memory/repo.ts";
import { readConfigFile, saveConfigText } from "../src/config/write.ts";
import { rollbackTo, setGroupMode } from "../src/config/edit.ts";
import { submitApproval } from "../src/approvals.ts";
import { setAdminSink } from "../src/notify.ts";
import type { CompactResult } from "../src/runner/compaction.ts";
import type { RunOpts, RunResult, Runner } from "../src/runner/types.ts";
import type { ToolCtx } from "../src/tools/registry.ts";

const CLIENT = { device_id: "dev_250_test", role: "client" as const };
let opSeq = 0;
const opId = (p = "op250") => `${p}_${String(++opSeq).padStart(6, "0")}`;

function req(method: Req["method"], path: string, body?: unknown, client_op_id?: string): Req {
  return {
    t: "req",
    id: ++opSeq,
    method,
    path,
    ...(body !== undefined ? { body } : {}),
    ...(client_op_id !== undefined ? { client_op_id } : {}),
  };
}

class FakeConn implements Conn {
  frames: Frame[] = [];
  ok = true;
  send(f: Frame) { this.frames.push(f); }
  writable() { return this.ok; }
  take() { const out = this.frames; this.frames = []; return out; }
}

function deferred<T = void>() {
  let resolve!: (v: T | PromiseLike<T>) => void;
  let reject!: (e?: unknown) => void;
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

// ── 1. War Room & Artifact stream sync + Pump error reset ───────────────────────────────────────────────────────

test("Issue #250-1: Pump streams room & artifact events and emits reset when #serve throws", async () => {
  const h = tempHome("i250-stream");
  const db = openDb(h.db);
  const rooms = new RoomService({ db });
  const artifacts = new ArtifactService({ db, blobs: h.blobs });
  const api = createApi({ db, blobs: h.blobs, hubSha: () => "testsha", rooms, artifacts });
  const conn = new FakeConn();

  try {
    const open = await api.dispatch(req("POST", "/api/v1/stream", { after: 0 }), { ...CLIENT, conn });
    assert.equal(open.status, 200);
    api.pump.tick();
    conn.take();

    // Create room + add member -> change_log room events reach stream with valid Room payload
    const created = rooms.createRoom({
      title: "联调作战室",
      goal: "验证实时同步",
      participants: [{ agent_id: "main", kind: "main", label: "主助手" }],
    });
    rooms.addMember(created.id, { agent_id: "spec:ops", kind: "specialist", label: "运维幕僚", specialist_id: "ops_helper" });
    api.pump.tick();
    const roomFrames = conn.take();
    const roomEv = roomFrames.find((f) => f.t === "ev" && f.entity === "room" && f.id === created.id);
    assert.ok(roomEv && roomEv.t === "ev" && roomEv.op === "upsert", "room ev must be delivered on stream");
    const parsedRoom = ENTITY_DATA.room.parse(roomEv.data);
    assert.equal(parsedRoom.title, "联调作战室");
    assert.equal(parsedRoom.participants.length, 2);

    // Publish + patch artifact -> change_log artifact events reach stream with valid Artifact payload
    const art = artifacts.publish({
      kind: "widget",
      name: "status-card",
      title: "状态卡片",
      html: "<div>hello</div>",
    });
    api.pump.tick();
    const artFrames1 = conn.take();
    const artEv1 = artFrames1.find((f) => f.t === "ev" && f.entity === "artifact" && f.id === art.id);
    assert.ok(artEv1 && artEv1.t === "ev" && artEv1.op === "upsert", "artifact publish ev must be delivered");
    assert.equal(ENTITY_DATA.artifact.parse(artEv1.data).allow_network, true);

    artifacts.patch(art.id, { allow_network: false, title: "离线卡片" });
    api.pump.tick();
    const artFrames2 = conn.take();
    const artEv2 = artFrames2.find((f) => f.t === "ev" && f.entity === "artifact" && f.id === art.id);
    assert.ok(artEv2 && artEv2.t === "ev" && artEv2.op === "upsert", "artifact patch ev must be delivered");
    const parsedArt = ENTITY_DATA.artifact.parse(artEv2.data);
    assert.equal(parsedArt.allow_network, false);
    assert.equal(parsedArt.title, "离线卡片");

    // Pump.tick(): if #serve throws, client must receive `{ t: "reset" }` instead of silent stream deletion
    const brokenConn = new FakeConn();
    const fakeDb = {
      one: db.one.bind(db),
      all: () => { throw new Error("simulated sqlite read error"); },
    } as unknown as Db;
    const pump = new Pump(fakeDb, h.blobs);
    pump.open(brokenConn, CLIENT, 0);
    assert.equal(pump.streams, 1);
    pump.tick();
    assert.equal(pump.streams, 0, "failed stream is removed");
    assert.ok(
      brokenConn.take().some((f) => f.t === "reset"),
      "failed stream must send { t: 'reset' } so the client re-syncs instead of hanging on a dead WS",
    );
  } finally {
    api.stop();
    db.close();
  }
});

// ── 2. War Room crash recovery, steer=false fallback & message idempotency ──────────────────────────────────────

test("Issue #250-2a: RoomService.recover() reconciles crashed queued/working rows and unblocks briefing watermarks", async () => {
  const h = tempHome("i250-room-recover");
  const db = openDb(h.db);
  let nowMs = 1_760_000_000_000;
  const seenBriefings: Array<{ agentId: string; locked: boolean; seen: number }> = [];
  const rooms = new RoomService({
    db,
    now: () => ++nowMs,
    onWakeParticipant: async (ctx) => {
      seenBriefings.push({
        agentId: ctx.participant.agent_id,
        locked: ctx.briefing.watermarkLocked,
        seen: ctx.briefing.seen,
      });
      return { text: `${ctx.participant.label} 已处理` };
    },
  });

  try {
    const room = rooms.createRoom({
      title: "恢复测试室",
      steward_id: "main",
      participants: [
        { agent_id: "main", kind: "main", label: "主助手" },
        { agent_id: "spec:a", kind: "specialist", label: "分析幕僚", specialist_id: "analyst" },
      ],
    });

    // Simulate rows left behind by an abrupt crash mid-turn
    db.tx(() => {
      db.run(
        `INSERT INTO room_messages(id, room_id, seq, author_kind, author_id, author_label, kind, text, mentions_json, reply_to_id, task_id, status, meta_json, ts)
         VALUES ('rmsg_owner_1', ?, 1, 'owner', 'owner', 'Owner', 'message', '先看下问题', '["main","spec:a"]', NULL, NULL, 'done', '{}', ?)`,
        room.id, nowMs,
      );
      db.run(
        `INSERT INTO room_messages(id, room_id, seq, author_kind, author_id, author_label, kind, text, mentions_json, reply_to_id, task_id, status, meta_json, ts)
         VALUES ('rmsg_stuck_work', ?, 2, 'agent', 'main', '主助手', 'message', '', '[]', 'rmsg_owner_1', NULL, 'working', '{}', ?)`,
        room.id, nowMs,
      );
      db.run(
        `INSERT INTO room_messages(id, room_id, seq, author_kind, author_id, author_label, kind, text, mentions_json, reply_to_id, task_id, status, meta_json, ts)
         VALUES ('rmsg_stuck_queue', ?, 3, 'agent', 'spec:a', '分析幕僚', 'message', '', '[]', 'rmsg_owner_1', NULL, 'queued', '{}', ?)`,
        room.id, nowMs,
      );
      db.run("UPDATE room_participants SET status = 'working' WHERE room_id = ? AND agent_id = 'main'", room.id);
    });

    const seqBefore = Number(db.one<{ s: number }>("SELECT COALESCE(MAX(seq), 0) AS s FROM change_log")!.s);
    const rec = rooms.recover();
    assert.deepEqual(rec, { messages: 2, participants: 1, rooms: 1 });

    // Stuck messages moved to error, stuck participant reset to idle, change_log emitted
    assert.equal(rooms.getMessage("rmsg_stuck_work")!.status, "error");
    assert.equal(rooms.getMessage("rmsg_stuck_queue")!.status, "error");
    assert.equal(JSON.parse(rooms.getMessage("rmsg_stuck_work")!.meta_json!).interrupted, true);
    assert.equal(rooms.mustRoom(room.id).participants.find((p) => p.agent_id === "main")!.status, "idle");
    const roomEmit = db.one<{ seq: number }>(
      "SELECT seq FROM change_log WHERE entity = 'room' AND ref = ? AND seq > ?",
      room.id,
      seqBefore,
    );
    assert.ok(roomEmit, "recover() must emit room change_log entry");

    // Second recover() is a clean no-op
    assert.deepEqual(rooms.recover(), { messages: 0, participants: 0, rooms: 0 });

    // Next peer wake must NOT have its briefing watermark pinned behind seq 2/3
    await rooms.postMessage(room.id, { text: "@分析幕僚 继续跟进", mentions: ["spec:a"] });
    await rooms.idle();
    assert.equal(seenBriefings.length, 1);
    assert.equal(seenBriefings[0]!.locked, false, "recovered messages must not pin peer briefing watermarks");
    assert.ok(seenBriefings[0]!.seen >= 4);
    assert.ok(rooms.mustRoom(room.id).participants.find((p) => p.agent_id === "spec:a")!.last_seq >= 4);
  } finally {
    db.close();
  }
});

test("Issue #250-2b: RoomService falls back to queueing when onSteer handler returns false", async () => {
  const h = tempHome("i250-room-steer-fallback");
  const db = openDb(h.db);
  const turn1Entered = deferred<void>();
  const turn1Release = deferred<void>();
  const wokeTriggers: string[] = [];
  let steerAttempts = 0;

  const rooms = new RoomService({
    db,
    onWakeParticipant: async (ctx) => {
      wokeTriggers.push(ctx.trigger.text);
      if (wokeTriggers.length === 1) {
        ctx.onSteer(async () => {
          steerAttempts++;
          return false; // Simulate runner.steer() returning false (turn not steerable)
        });
        turn1Entered.resolve();
        await turn1Release.promise;
        return { text: "第一轮完成" };
      }
      return { text: `回退排队收到：${ctx.trigger.text}` };
    },
  });

  try {
    const room = rooms.createRoom({
      title: "插话回退室",
      steward_id: "main",
      participants: [{ agent_id: "main", kind: "main", label: "主助手" }],
    });

    await rooms.postMessage(room.id, { text: "第一句任务" });
    await turn1Entered.promise;

    const steered = await rooms.postMessage(room.id, { text: "插话补充要求", mode: "steer" });
    assert.equal(steerAttempts, 1);
    assert.equal(steered.steered, false, "false from onSteer must report steered=false");
    assert.equal(steered.queued, true, "false from onSteer must fall back to queueing");
    assert.deepEqual(steered.woken, ["main"]);

    turn1Release.resolve();
    await rooms.idle();
    assert.deepEqual(wokeTriggers, ["第一句任务", "插话补充要求"]);
    const msgs = rooms.listMessages(room.id, { limit: 20 }).messages;
    assert.ok(msgs.some((m) => m.text.includes("回退排队收到：插话补充要求")));
  } finally {
    db.close();
  }
});

test("Issue #250-2c: POST /api/v1/rooms/:id/messages deduplicates on (room_id, client_op_id) across crash retry", async () => {
  const h = tempHome("i250-room-idem");
  const db = openDb(h.db);
  let wakeCount = 0;
  const rooms = new RoomService({
    db,
    onWakeParticipant: async () => {
      wakeCount++;
      return { text: `回复 #${wakeCount}` };
    },
  });
  const api = createApi({ db, blobs: h.blobs, hubSha: () => "testsha", rooms });

  try {
    const room = rooms.createRoom({
      title: "幂等测试室",
      steward_id: "main",
      participants: [{ agent_id: "main", kind: "main", label: "主助手" }],
    });

    const op = opId("room_idem");
    const r1 = await api.dispatch(
      req("POST", `/api/v1/rooms/${room.id}/messages`, { text: "只发这一次" }, op),
      CLIENT,
    );
    assert.equal(r1.status, 200);
    const body1 = RoomMessageCreateRes.parse(r1.body);
    await rooms.idle();
    assert.equal(wakeCount, 1);

    // Simulate Hub crashing AFTER room_messages committed and BEFORE withOpAsync wrote client_ops
    db.run("DELETE FROM client_ops WHERE client_op_id = ?", op);

    // Client retries with the same client_op_id
    const r2 = await api.dispatch(
      req("POST", `/api/v1/rooms/${room.id}/messages`, { text: "只发这一次" }, op),
      CLIENT,
    );
    assert.equal(r2.status, 200);
    const body2 = RoomMessageCreateRes.parse(r2.body);
    await rooms.idle();

    assert.equal(body2.message.id, body1.message.id, "crash retry must return original message");
    assert.equal(body2.message.seq, body1.message.seq);
    assert.equal(wakeCount, 1, "crash retry must NOT wake agent a second time");
    const ownerMsgs = db.all("SELECT * FROM room_messages WHERE room_id = ? AND author_kind = 'owner'", room.id);
    assert.equal(ownerMsgs.length, 1, "no duplicate owner message inserted");

    // Reusing the same client_op_id with different text even after client_ops is absent -> 409
    db.run("DELETE FROM client_ops WHERE client_op_id = ?", op);
    const conflict = await api.dispatch(
      req("POST", `/api/v1/rooms/${room.id}/messages`, { text: "换成另一句话" }, op),
      CLIENT,
    );
    assert.equal(conflict.status, 409);
  } finally {
    api.stop();
    db.close();
  }
});

// ── 3. Dispatcher & Runner concurrency locks ────────────────────────────────────────────────────────────────────

test("Issue #250-3a: Dispatcher.#steer re-checks active run after await runner.steer() and avoids orphaned processing rows", async () => {
  const h = await w1dHome("i250-disp-steer", { port: 1 });
  const db = openDb(h.db);
  const run1Started = deferred<void>();
  const run1Release = deferred<void>();
  const steerGate = deferred<void>();
  let runCount = 0;
  const runInputs: string[] = [];

  const runner: Runner = {
    async run(o: RunOpts): Promise<RunResult> {
      runCount++;
      runInputs.push(o.input);
      if (runCount === 1) {
        run1Started.resolve();
        await run1Release.promise;
      }
      return {
        output: `done-${runCount}`,
        fullText: `done-${runCount}`,
        session_ref: "sess-1",
        stop: "done",
        usage: { input: 1, output: 1, cacheRead: 0, cacheWrite: 0 },
        tools: [],
        undelivered: [],
      };
    },
    async steer() {
      // Suspend until run 1 finishes and exits #active, then resolve true (classic steer-vs-finish race)
      await steerGate.promise;
      return true;
    },
  };

  const d = new Dispatcher({ db, h, runner });
  d.start(25);
  try {
    ingest(db, {
      lane: "console:main", kind: "user", source: "device:dev1", source_msg_id: "m1", device_id: "dev1",
      payload: { text: "第一条", owner: true }, turn: { channel: "client", surface: "client", lane: "console:main" },
    });
    await run1Started.promise;

    const steeredRow = ingest(db, {
      lane: "console:main", kind: "user", source: "device:dev1", source_msg_id: "m2", device_id: "dev1",
      payload: { text: "竞态插话", owner: true }, turn: { channel: "client", surface: "client", lane: "console:main" },
    });
    // Let #tick enter #steer and suspend on steerGate
    await new Promise((r) => setTimeout(r, 40));

    // Finish run 1 BEFORE runner.steer resolves
    run1Release.resolve();
    await until(() => d.activeRun("console:main") === undefined, 3000, "run 1 exits #active");

    // Now resolve runner.steer -> true; Dispatcher must NOT stamp m2 as processing on dead run 1!
    steerGate.resolve();
    await d.idle(5000);

    const row = db.one<{ status: string }>("SELECT status FROM inbox WHERE id = ?", steeredRow.id)!;
    assert.equal(row.status, "done", "m2 must be picked up and completed by run 2 instead of stranded in processing");
    assert.equal(runCount, 2);
    assert.match(runInputs[1]!, /竞态插话/);
  } finally {
    await d.stop(1000);
    db.close();
  }
});

test("Issue #250-3b: Dispatcher.compactLane locks per lane, does not block other lanes on #ticking, and bumps /compact tries", async () => {
  const h = await w1dHome("i250-disp-compact", { port: 1 });
  const db = openDb(h.db);
  const compactStarted = deferred<void>();
  const compactRelease = deferred<void>();
  const laneRuns: string[] = [];
  let compactActive = false;
  let overlappedLaneA = false;

  const runner: Runner & { compact: (lane: string) => Promise<CompactResult> } = {
    async run(o: RunOpts): Promise<RunResult> {
      laneRuns.push(o.lane);
      if (o.lane === "console:t:a" && compactActive) overlappedLaneA = true;
      return {
        output: "ok", fullText: "ok", session_ref: `s-${o.lane}`, stop: "done",
        usage: { input: 1, output: 1, cacheRead: 0, cacheWrite: 0 }, tools: [], undelivered: [],
      };
    },
    async steer() { return false; },
    async compact(lane: string): Promise<CompactResult> {
      if (lane === "console:t:a") {
        compactActive = true;
        compactStarted.resolve();
        await compactRelease.promise;
        compactActive = false;
      }
      return { ok: true, compacted: true, message: "压缩完成" };
    },
  };

  const d = new Dispatcher({ db, h, runner });
  d.start(25);
  try {
    const cmpInbox = ingest(db, {
      lane: "console:t:a", kind: "command", source: "device:dev1", source_msg_id: "cmp1", device_id: "dev1",
      payload: { text: "/compact", owner: true }, turn: { channel: "client", surface: "client", lane: "console:t:a" },
    });
    await compactStarted.promise;

    // 1) /compact row must have tries bumped to 1 while processing
    const cmpRow = db.one<{ status: string; tries: number }>("SELECT status, tries FROM inbox WHERE id = ?", cmpInbox.id)!;
    assert.equal(cmpRow.status, "processing");
    assert.equal(cmpRow.tries, 1, "/compact must increment tries");

    // 2) Concurrent compactLane on same lane must be rejected by lane lock
    const dupCmp = await d.compactLane("console:t:a");
    assert.equal(dupCmp.ok, false);

    // 3) New message on lane A must wait behind lane A's compaction lock
    ingest(db, {
      lane: "console:t:a", kind: "user", source: "device:dev1", source_msg_id: "a_after", device_id: "dev1",
      payload: { text: "压缩后再跑", owner: true }, turn: { channel: "client", surface: "client", lane: "console:t:a" },
    });

    // 4) Independent lane B MUST dispatch immediately while lane A is still compacting (#ticking is not held!)
    ingest(db, {
      lane: "console:t:b", kind: "user", source: "device:dev1", source_msg_id: "b1", device_id: "dev1",
      payload: { text: "别的会话", owner: true }, turn: { channel: "client", surface: "client", lane: "console:t:b" },
    });
    await until(() => laneRuns.includes("console:t:b"), 3000, "lane B runs while lane A compacts");
    assert.equal(laneRuns.includes("console:t:a"), false, "lane A must not start run while compacting");

    // Release lane A compaction -> lane A's queued message now runs cleanly
    compactRelease.resolve();
    await d.idle(5000);
    assert.equal(overlappedLaneA, false, "lane A run must never overlap compactLane");
    assert.ok(laneRuns.includes("console:t:a"), "lane A queued message runs after compaction finishes");
  } finally {
    await d.stop(1000);
    db.close();
  }
});

test("Issue #250-3c: AgyAcpRunner guards compact with lane.running, awaits active steer RPC > 50ms, and escalates SIGTERM->SIGKILL", async () => {
  const h = tempHome("i250-agy-locks");
  useConfigDir(h.config);
  writeFileSync(join(h.config, "models.yaml"), "harness:\n  kind: agy-acp\n  model: gemini-4-neon\n  thought_level: high\n");
  loadAll();
  const db = openDb(h.db);

  const fakeAgy = join(h.root, "fake-agy-250.mjs");
  writeFileSync(
    fakeAgy,
    `
import { createInterface } from "node:readline";
// Ignore SIGTERM when IGNORE_SIGTERM=1 so we verify SIGTERM -> SIGKILL escalation!
if (process.env.IGNORE_SIGTERM === "1") {
  process.on("SIGTERM", () => {});
  // Keep process alive even after stdin EOF so #closeLane must escalate SIGTERM -> SIGKILL
  setInterval(() => {}, 10_000);
}
const rl = createInterface({ input: process.stdin });
const send = (m) => process.stdout.write(JSON.stringify(m) + "\\n");
let mainActive = false;
rl.on("line", (line) => {
  const msg = JSON.parse(line);
  if (msg.method === "initialize") {
    send({ jsonrpc: "2.0", id: msg.id, result: { protocolVersion: 1, agentCapabilities: {} } });
  } else if (msg.method === "session/new") {
    send({ jsonrpc: "2.0", id: msg.id, result: { sessionId: "sess-250" } });
  } else if (msg.method === "session/set_config_option") {
    send({ jsonrpc: "2.0", id: msg.id, result: {} });
  } else if (msg.method === "session/compact") {
    setTimeout(() => {
      send({ jsonrpc: "2.0", id: msg.id, result: { summary: "ok-compact" } });
    }, 180);
  } else if (msg.method === "session/prompt") {
    const txt = msg.params?.prompt?.[0]?.text || "";
    if (txt === "main-turn") {
      mainActive = true;
      setTimeout(() => {
        mainActive = false;
        send({ jsonrpc: "2.0", method: "session/update", params: { update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "main-reply" } } } });
        send({ jsonrpc: "2.0", id: msg.id, result: { stopReason: "end_turn" } });
      }, 60);
    } else if (txt === "slow-steer") {
      // Finishes 160ms AFTER main-turn finishes (well beyond the old 50ms race window!)
      setTimeout(() => {
        send({ jsonrpc: "2.0", method: "session/update", params: { update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "steer-reply" } } } });
        send({ jsonrpc: "2.0", id: msg.id, result: { stopReason: "end_turn" } });
      }, 220);
    } else if (txt === "hung-steer") {
      // Never responds; should trigger steerDrainMs drop
    } else {
      send({ jsonrpc: "2.0", method: "session/update", params: { update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "echo:" + txt } } } });
      send({ jsonrpc: "2.0", id: msg.id, result: { stopReason: "end_turn" } });
    }
  }
});
`,
    "utf8",
  );

  const spawnedProcs: Array<ReturnType<typeof spawn>> = [];
  let ignoreTerm = false;
  const runner = new AgyAcpRunner(h.pi, {
    steerDrainMs: 1_500,
    killGraceMs: 120,
    spawnFn: ((_bin: string, _args: string[], opts: any) => {
      const child = spawn(process.execPath, [fakeAgy], {
        ...opts,
        env: { ...(opts?.env ?? {}), ...(ignoreTerm ? { IGNORE_SIGTERM: "1" } : {}) },
      });
      spawnedProcs.push(child);
      return child;
    }) as typeof spawn,
  });

  const makeCtx = (lane: string, run_id: string): ToolCtx => ({
    db, h, run_id, lane, src: "owner@client", col: "typed",
    turn: { channel: "client", surface: "client", lane, src: "owner@client" },
    replies: 0,
  });

  try {
    // Warm up lane
    const r0 = await runner.run({
      lane: "lane:c", role: "main", tier: "chat", system: "SOUL", input: "warm",
      tools: [], ctx: makeCtx("lane:c", "r0"), token: "t", signal: new AbortController().signal, onItem: () => {},
    });
    assert.equal(r0.stop, "done");

    // 1) compact() holds lane.running: concurrent compact() and concurrent run() both rejected cleanly
    const cmp1P = runner.compact("lane:c");
    const cmp2 = await runner.compact("lane:c");
    assert.equal(cmp2.ok, false, "concurrent compact() must be rejected by lane.running");
    const overlapRun = await runner.run({
      lane: "lane:c", role: "main", tier: "chat", session_ref: r0.session_ref, system: "SOUL", input: "during-compact",
      tools: [], ctx: makeCtx("lane:c", "r-overlap"), token: "t", signal: new AbortController().signal, onItem: () => {},
    });
    assert.equal(overlapRun.stop, "error", "concurrent run() must not clobber compacting lane");
    const cmp1 = await cmp1P;
    assert.equal(cmp1.ok, true);
    assert.equal(cmp1.summary, "ok-compact");

    // 2) Active steer RPC finishing 160ms after main prompt completes (>50ms) must be awaited and delivered
    const steerRunP = runner.run({
      lane: "lane:c", role: "main", tier: "chat", session_ref: r0.session_ref, system: "SOUL", input: "main-turn",
      tools: [], ctx: makeCtx("lane:c", "r-steer-wait"), token: "t", signal: new AbortController().signal, onItem: () => {},
    });
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(await runner.steer("lane:c", "slow-steer", 501), true);
    const steerRes = await steerRunP;
    assert.equal(steerRes.stop, "done");
    assert.deepEqual(steerRes.undelivered, [], "slow steer RPC completing within drain window must be delivered");
    assert.match(steerRes.fullText, /steer-reply/);

    // 3) #closeLane escalates SIGTERM -> SIGKILL for a child ignoring SIGTERM
    ignoreTerm = true;
    await runner.run({
      lane: "lane:stubborn", role: "main", tier: "chat", system: "SOUL", input: "hello",
      tools: [], ctx: makeCtx("lane:stubborn", "r-stubborn"), token: "t", signal: new AbortController().signal, onItem: () => {},
    });
    const stubbornChild = spawnedProcs[spawnedProcs.length - 1]!;
    assert.equal(stubbornChild.exitCode, null);
    assert.equal(stubbornChild.signalCode, null);
    runner.close();
    await until(() => stubbornChild.exitCode !== null || stubbornChild.signalCode !== null, 3000, "SIGKILL escalation");
    assert.equal(stubbornChild.signalCode, "SIGKILL", "child ignoring SIGTERM must be killed by SIGKILL");
  } finally {
    runner.close();
    db.close();
    useConfigDir(undefined);
  }
});

test("Issue #250-3d: PiRunner preserves attempt-1 steered input across HTTP-400 transcript-repair retry", async () => {
  const attempt1Hit = deferred<void>();
  const attempt1Release = deferred<void>();
  let llmCalls = 0;
  let sessFile = "";
  const seenBodies: Array<{ messages?: unknown[] }> = [];

  const llmSrv = http.createServer((req, res) => {
    const chunks: Buffer[] = [];
    req.on("data", (c: Buffer) => chunks.push(c)).on("end", async () => {
      const body = JSON.parse(Buffer.concat(chunks).toString("utf8") || "{}") as { model?: string; messages?: unknown[] };
      seenBodies.push(body);
      const n = llmCalls++;
      if (n === 0) {
        attempt1Hit.resolve();
        await attempt1Release.promise;
      }
      const stillBroken = sessFile && readFileSync(sessFile, "utf8").includes('"broken"');
      if (stillBroken) {
        res.writeHead(400, { "content-type": "application/json" }).end(
          JSON.stringify({
            type: "error",
            error: {
              type: "invalid_request_error",
              message: "messages.1: An assistant message with 'tool_calls' must be followed by tool messages",
            },
          }),
        );
        return;
      }
      res.writeHead(200, { "content-type": "text/event-stream" }).end(
        sse({ text: "修复后重试成功。" }, String(body.model ?? ""), n),
      );
    });
  });
  await new Promise<void>((r) => llmSrv.listen(0, "127.0.0.1", () => r()));
  const llmPort = (llmSrv.address() as { port: number }).port;

  const h = await w1dHome("i250-pi-steer-400", { port: llmPort });
  const db = openDb(h.db);
  const proxy = await startProxy(db, h.blobs, 0);
  const proxyBase = `http://127.0.0.1:${(proxy.address() as { port: number }).port}/llm`;
  const runner = new PiRunner(h.pi, proxyBase);

  try {
    sessFile = join(runner.dirs.sessions, "retry-400-steer.jsonl");
    writeFileSync(
      sessFile,
      [
        JSON.stringify({ type: "session", version: 3, id: "s-400", timestamp: "2026-12-01T00:00:00.000Z", cwd: runner.dirs.cwd }),
        JSON.stringify({ type: "message", id: "m1", parentId: null, timestamp: "2026-12-01T00:00:01.000Z", message: { role: "user", content: [{ type: "text", text: "你好" }], timestamp: 1 } }),
      ].join("\n") + "\n",
      "utf8",
    );

    db.run("INSERT INTO runs(id, lane, session_key, role, tier, status, started) VALUES ('r_pi400', 'client:main', 'client:main', 'main', 'chat', 'running', ?)", Date.now());
    const tok = issueToken(db, { run_id: "r_pi400", tier: "chat", requester: "main" });

    const runP = runner.run({
      lane: "client:main",
      role: "main",
      tier: "chat",
      session_ref: sessFile,
      system: "SOUL",
      input: "继续",
      tools: [],
      ctx: {
        db, h, run_id: "r_pi400", lane: "client:main", src: "owner@client", col: "typed",
        turn: { channel: "client", surface: "client", lane: "client:main", src: "owner@client" },
        replies: 0,
      },
      token: tok,
      signal: new AbortController().signal,
      onItem: () => {},
    });

    await attempt1Hit.promise;
    // Inject a steer while attempt 1 is streaming!
    assert.equal(await runner.steer("client:main", "首轮插话", 777), true);
    // Append a malformed JSONL line so repairSessionJsonl() repairs the file and triggers retry attempt 2 on HTTP 400
    appendFileSync(sessFile, '{"type":"message","broken":\n', "utf8");
    attempt1Release.resolve();

    const res = await runP;
    revokeRun(db, "r_pi400");
    assert.equal(res.stop, "done", res.error ?? "expected retry attempt 2 to succeed");
    assert.equal(res.output, "修复后重试成功。");
    assert.ok(llmCalls >= 2, "must have retried after transcript repair");
    const lastBodyJson = JSON.stringify(seenBodies[seenBodies.length - 1]?.messages ?? []);
    assert.ok(
      lastBodyJson.includes("首轮插话") || res.undelivered.includes(777),
      "attempt-1 steer must either be delivered in repaired attempt 2 or returned in undelivered (never lost)",
    );
  } finally {
    await new Promise<void>((r) => proxy.close(() => r()));
    await new Promise<void>((r) => llmSrv.close(() => r()));
    db.close();
    useConfigDir(undefined);
  }
});

// ── 4. Write linearizability ────────────────────────────────────────────────────────────────────────────────────

test("Issue #250-4a: thread message idempotent resend returns valid seq even after later writes or change_log pruning", async () => {
  const h = tempHome("i250-msg-seq");
  const db = openDb(h.db);
  const api = createApi({ db, blobs: h.blobs, hubSha: () => "testsha" });

  try {
    const t = ThreadRes.parse((await api.dispatch(req("POST", "/api/v1/threads", {}, opId("th")), CLIENT)).body).thread;
    const op = opId("msg");
    const first = await api.dispatch(req("POST", `/api/v1/threads/${t.id}/messages`, { text: "测试线性一致性" }, op), CLIENT);
    assert.equal(first.status, 200);
    assert.ok(typeof first.seq === "number" && first.seq > 0);
    const inputId = MessageRes.parse(first.body).input.id;

    // Immediate resend returns exact same seq
    const retry0 = await api.dispatch(req("POST", `/api/v1/threads/${t.id}/messages`, { text: "测试线性一致性" }, op), CLIENT);
    assert.equal(retry0.status, 200);
    assert.equal(MessageRes.parse(retry0.body).input.id, inputId);
    assert.equal(retry0.seq, first.seq);

    // Emit unrelated change_log entries after the message
    db.emit("thread", t.id);
    db.emit("thread", t.id);

    const retry1 = await api.dispatch(req("POST", `/api/v1/threads/${t.id}/messages`, { text: "测试线性一致性" }, op), CLIENT);
    assert.equal(retry1.status, 200);
    assert.equal(MessageRes.parse(retry1.body).input.id, inputId);
    assert.ok(typeof retry1.seq === "number" && retry1.seq >= first.seq, "resend returns a valid seq >= original seq");

    // Even if change_log was pruned, resend still returns headSeq (never undefined)
    db.run("DELETE FROM change_log");
    const retry2 = await api.dispatch(req("POST", `/api/v1/threads/${t.id}/messages`, { text: "测试线性一致性" }, op), CLIENT);
    assert.equal(retry2.status, 200);
    assert.ok(typeof retry2.seq === "number" && retry2.seq >= first.seq, "pruned resend falls back to headSeq");
  } finally {
    api.stop();
    db.close();
  }
});

test("Issue #250-4b: proposals/:id/decide checks explicit draft_version (409 on stale) and reads consistent draft_version when omitted", async () => {
  const h = await w1dHome("i250-prop-ver");
  const db = openDb(h.db);
  db.run(
    "INSERT INTO devices(id, name, role, public_key, created_at) VALUES (?, 'Test Phone', 'client', ?, ?)",
    CLIENT.device_id,
    Buffer.alloc(32, 1),
    Date.now(),
  );
  const api = createApi({
    db,
    blobs: h.blobs,
    hubSha: () => "testsha",
    itself: { writes: { agentHome: h.agentHome, secretsFile: h.secrets, keysDir: h.keys } },
  });

  try {
    const aid = submitApproval(db, {
      kind: "proposal",
      title: "测试提案卡",
      draft: "版本一草稿",
    });
    const propId = Number(
      db.run(
        `INSERT INTO proposals(ts, tier, target, route, problem, hypothesis, change, evidence_json, status, approval_id)
         VALUES (?, 'B', 'tuning/demo.md', 'admin', 'p', 'h', 'c', '["e1","e2"]', 'proposed', ?)`,
        Date.now(),
        aid,
      ).lastInsertRowid,
    );

    // Advance card draft_version from 1 -> 2 (e.g. proposal card refreshed)
    db.run("UPDATE approvals SET draft = '版本二草稿', draft_version = 2 WHERE id = ?", aid);

    // Invalid draft_version -> 400
    const badVer = await api.dispatch(
      req("POST", `/api/v1/proposals/${propId}/decide`, { action: "approve", draft_version: 0 }, opId("prop_bad")),
      CLIENT,
    );
    assert.equal(badVer.status, 400);

    // Stale draft_version = 1 must be rejected with 409
    const stale = await api.dispatch(
      req("POST", `/api/v1/proposals/${propId}/decide`, { action: "approve", draft_version: 1 }, opId("prop_stale")),
      CLIENT,
    );
    assert.equal(stale.status, 409, "stale draft_version must fail with 409");

    // Matching draft_version = 2 succeeds
    const ok = await api.dispatch(
      req("POST", `/api/v1/proposals/${propId}/decide`, { action: "approve", draft_version: 2 }, opId("prop_ok")),
      CLIENT,
    );
    assert.equal(ok.status, 200, JSON.stringify(ok.body));
    assert.equal(db.one<{ status: string }>("SELECT status FROM approvals WHERE id = ?", aid)!.status, "approved");

    // Legacy caller omitting draft_version still reads consistent version in tx and succeeds
    const aid2 = submitApproval(db, { kind: "proposal", title: "测试提案卡二", draft: "草稿" });
    const propId2 = Number(
      db.run(
        `INSERT INTO proposals(ts, tier, target, route, problem, hypothesis, change, evidence_json, status, approval_id)
         VALUES (?, 'B', 'tuning/demo2.md', 'admin', 'p', 'h', 'c', '["e1","e2"]', 'proposed', ?)`,
        Date.now(),
        aid2,
      ).lastInsertRowid,
    );
    const legacy = await api.dispatch(
      req("POST", `/api/v1/proposals/${propId2}/decide`, { action: "reject", note: "先不要" }, opId("prop_leg")),
      CLIENT,
    );
    assert.equal(legacy.status, 200, JSON.stringify(legacy.body));
  } finally {
    api.stop();
    db.close();
    useConfigDir(undefined);
  }
});

test("Issue #250-4c: setGroupMode serializes in repoQueue, saveConfigText linearizes audit & reread, and rollbackTo enforces optional expectedHash CAS", async () => {
  const h = tempHome("i250-cfg-linear");
  useConfigDir(h.config);
  await ensureConfigRepo(h.config);
  writeFileSync(
    join(h.config, "groups.yaml"),
    "default: disabled\ngroups:\n  oc_g1: { name: \"群一\", activation: disabled }\n  oc_g2: { name: \"群二\", activation: disabled }\n",
  );
  await git(h.config, "add", "-A");
  await git(h.config, "commit", "-qm", "seed groups");
  loadAll();
  const db = openDb(h.db);
  setAdminSink(() => {});

  try {
    // 1) Concurrent setGroupMode on two different groups must serialize inside repoQueue with zero 409 conflicts
    const [g1, g2] = await Promise.all([
      setGroupMode(db, "oc_g1", { mode: "mention", ack: true }, "群一", { actor: "device:dev1" }),
      setGroupMode(db, "oc_g2", { mode: "mention", ack: true }, "群二", { actor: "device:dev1" }),
    ]);
    assert.equal(g1.ok, true, "first concurrent setGroupMode succeeds");
    assert.equal(g2.ok, true, "second concurrent setGroupMode must not hit spurious 409");
    const groupsText = readConfigFile("groups.yaml").text;
    assert.match(groupsText, /oc_g1:[\s\S]*activation:\s*when_mentioned/);
    assert.match(groupsText, /oc_g2:[\s\S]*activation:\s*when_mentioned/);

    // 2) Concurrent saveConfigText calls keep config_changes insertion order aligned with git commit order and return each writer's own snapshot
    const gate0 = readConfigFile("gate.yaml");
    const cons0 = readConfigFile("console.yaml");
    const [s1, s2] = await Promise.all([
      saveConfigText(db, "gate.yaml", "proactive_daily_cap: 1\n", gate0.hash, { source: "console", actor: "device:a", what: "cap1" }),
      saveConfigText(db, "console.yaml", "mcp_open: false\n", cons0.hash, { source: "console", actor: "device:b", what: "mcp0" }),
    ]);
    assert.equal(s1.text, "proactive_daily_cap: 1\n");
    assert.equal(s2.text, "mcp_open: false\n");
    const auditFiles = db.all<{ file: string }>(
      "SELECT file FROM config_changes WHERE file IN ('gate.yaml', 'console.yaml') ORDER BY id ASC",
    ).map((r) => r.file);
    assert.deepEqual(auditFiles, ["gate.yaml", "console.yaml"]);

    // 3) rollbackTo supports optional expectedHash CAS: stale hash -> 409, matching hash -> 200 (narrowing rollback from 2 -> 1)
    const shaCap1 = s1.sha!;
    const s1b = await saveConfigText(db, "gate.yaml", "proactive_daily_cap: 2\n", s1.hash, { source: "console", actor: "device:a", what: "cap2" });
    assert.ok(s1b.changed);
    const staleRb = await rollbackTo(db, "gate.yaml", { sha: shaCap1, expectedHash: gate0.hash }, { actor: "device:a" });
    assert.equal(staleRb.ok, false);
    if (!staleRb.ok) assert.equal(staleRb.refused.status, 409);

    const okRb = await rollbackTo(db, "gate.yaml", { sha: shaCap1, expectedHash: s1b.hash }, { actor: "device:a" });
    assert.equal(okRb.ok, true, "rollbackTo succeeds when expectedHash matches current file");
    assert.equal(readConfigFile("gate.yaml").text, "proactive_daily_cap: 1\n");
  } finally {
    db.close();
    useConfigDir(undefined);
  }
});
