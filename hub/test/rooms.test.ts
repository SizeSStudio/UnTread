// Wave 2: Multi-Agent War Rooms tests — pure routing, watermark-locked delta briefing,
// RoomService CRUD, parallel per-participant chains, WAKE_BUDGET anti-loop guard,
// anchored mid-turn steer, Room ↔ Task bidirectional channel (Eta #1079), and room_* tools.
// All data is fictional.
import { test } from "node:test";
import assert from "node:assert/strict";
import { ambientHome } from "./helpers.ts";
import { loadAll, useConfigDir } from "../src/config/load.ts";
import { refreshKnown } from "../src/tools/redact.ts";
import { callTool, toolNamed, type ToolCtx } from "../src/tools/registry.ts";
import { colOf } from "../src/turn.ts";
import {
  BACKGROUND_DELIMITER,
  buildBriefing,
  DEFAULT_WAKE_BUDGET,
  judgeMention,
  MAX_BRIEFING_ROW_CHARS,
  MAX_BRIEFING_ROWS,
  parseMentions,
  registerRoomTools,
  resolveNamed,
  RoomService,
  routeOwnerMessage,
  setRoomRuntime,
  type BriefingMessage,
} from "../src/rooms/index.ts";

const SECRET = "zz-fictional-room-secret-8844";

registerRoomTools();

function deferred<T = void>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

async function setupRoomEnv(opts: ConstructorParameters<typeof RoomService>[0] extends infer O ? Partial<O> : never = {}) {
  const { h, db } = await ambientHome(
    "rooms",
    { "people.yaml": "owner:\n  name: 小测\n" },
    `ROOM_SECRET=${SECRET}\n`,
  );
  useConfigDir(h.config);
  loadAll();
  refreshKnown();
  const service = new RoomService({ db, ...opts });
  return { h, db, service };
}

test("routing: deterministic priority (@mentions -> steward -> sole member -> nobody) and @mention parser", () => {
  const members = [
    { agent_id: "main", label: "主助手", kind: "main" },
    { agent_id: "specialist:arch", label: "架构师", kind: "specialist" },
    { agent_id: "node:local:claude", label: "Code Reviewer", kind: "node_agent" },
  ];

  // 1. Parser handles English/Chinese labels, agent_ids, quoted multi-word names, case-insensitivity, ignores emails & never adds strangers
  const parsed = parseMentions(
    '请 @架构师 和 @"code reviewer" 一起看下 @specialist:arch 与 @stranger，联系 noreply@anthropic.com',
    members,
  );
  assert.deepEqual(parsed.ids, ["specialist:arch", "node:local:claude"]);
  assert.deepEqual(parsed.unknown, ["stranger"]);

  // Bare agent_id + Chinese punctuation boundary
  const parsedId = parseMentions("@MAIN，帮忙同步一下 @Node:Local:Claude。", members);
  assert.deepEqual(parsedId.ids, ["main", "node:local:claude"]);
  assert.deepEqual(parsedId.unknown, []);

  // resolveNamed never wakes self
  const named = resolveNamed(["@架构师", "@主助手", "@外人"], members, "main");
  assert.deepEqual(named.ids, ["specialist:arch"]);
  assert.deepEqual(named.unknown, ["@外人"]);

  // 2. Routing rule 1: @mentioned current members win over steward (strangers filtered out)
  const r1 = routeOwnerMessage({
    members: ["main", "specialist:arch", "node:local:claude"],
    mentions: ["stranger", "specialist:arch", "node:local:claude", "specialist:arch"],
    steward: "main",
  });
  assert.deepEqual(r1.targets, ["specialist:arch", "node:local:claude"]);
  assert.deepEqual(r1.named, ["specialist:arch", "node:local:claude"]);
  assert.equal(r1.reason, "mentions");

  // 3. Routing rule 2: steward fallback when no valid room members were mentioned
  const r2 = routeOwnerMessage({
    members: ["main", "specialist:arch"],
    mentions: ["stranger"],
    steward: "main",
  });
  assert.deepEqual(r2.targets, ["main"]);
  assert.deepEqual(r2.named, []);
  assert.equal(r2.reason, "steward");

  // 4. Routing rule 3: sole member fallback when steward is absent or no longer a member
  const r3 = routeOwnerMessage({
    members: ["specialist:arch"],
    mentions: [],
    steward: "main", // left the room
  });
  assert.deepEqual(r3.targets, ["specialist:arch"]);
  assert.equal(r3.reason, "sole_member");

  // 5. Routing rule 4: multiple members with no present steward -> wake nobody with clear explanation
  const r4 = routeOwnerMessage({
    members: ["specialist:arch", "node:local:claude"],
    mentions: [],
    steward: "main",
  });
  assert.deepEqual(r4.targets, []);
  assert.equal(r4.reason, "no_route");
  assert.ok(r4.explanation && r4.explanation.includes("未唤醒"));

  // Empty room -> wake nobody with clear explanation
  const r5 = routeOwnerMessage({ members: [], mentions: [], steward: "main" });
  assert.deepEqual(r5.targets, []);
  assert.equal(r5.reason, "no_route");
  assert.ok(r5.explanation && r5.explanation.length > 0);

  // Wake budget verdicts
  assert.equal(DEFAULT_WAKE_BUDGET, 5);
  assert.equal(judgeMention(1, 5), "wake");
  assert.equal(judgeMention(4, 5), "wake");
  assert.equal(judgeMention(5, 5), "wake_last");
  assert.equal(judgeMention(6, 5), "capped");
  assert.equal(judgeMention(1, 0), "capped");
});

test("briefing: watermark lock on IN_FLIGHT peer reply, addressee annotations, 100-row & 2000-char caps", () => {
  const labels: Record<string, string> = {
    a: "Alpha",
    b: "Beta",
    c: "Gamma",
  };
  const agentLabel = (id: string) => labels[id] ?? id;

  // Scenario A: Earlier message to Alpha & Beta; Alpha finished replying, Beta is still `working`.
  // Now owner addresses Gamma. Gamma's watermark MUST stay locked before Beta's in-flight row!
  const msg1: BriefingMessage = {
    id: "m1",
    seq: 1,
    author_kind: "owner",
    author_id: "owner",
    author_label: "Owner",
    kind: "message",
    text: "请 Alpha 和 Beta 评估方案",
    mentions: ["a", "b"],
    status: "done",
    meta_json: JSON.stringify({ woke: ["a", "b"] }),
  };
  const replyA: BriefingMessage = {
    id: "m2",
    seq: 2,
    author_kind: "agent",
    author_id: "a",
    author_label: "Alpha",
    kind: "message",
    text: "Alpha 认为方案可行。",
    mentions: [],
    reply_to_id: "m1",
    status: "done",
  };
  const replyBWorking: BriefingMessage = {
    id: "m3",
    seq: 3,
    author_kind: "agent",
    author_id: "b",
    author_label: "Beta",
    kind: "message",
    text: "",
    mentions: [],
    reply_to_id: "m1",
    status: "working",
  };
  const triggerC: BriefingMessage = {
    id: "m4",
    seq: 4,
    author_kind: "owner",
    author_id: "owner",
    author_label: "Owner",
    kind: "message",
    text: "@Gamma 准备测试计划",
    mentions: ["c"],
    status: "done",
    meta_json: JSON.stringify({ woke: ["c"] }),
  };

  const b1 = buildBriefing({
    roomTitle: "发布作战室",
    me: "c",
    lastSeq: 0,
    rows: [msg1, replyA, replyBWorking, triggerC],
    trigger: triggerC,
    agentLabel,
  });

  assert.equal(b1.watermarkLocked, true, "watermark must lock when earlier peer reply is IN_FLIGHT");
  assert.equal(b1.seen, 2, "seen must stop at seq 2 (before IN_FLIGHT seq 3)");
  assert.match(b1.text, /\(to Alpha, Beta; Alpha replied; Beta still answering\)/);
  assert.match(b1.text, /- Beta is still answering/);
  assert.ok(b1.text.includes(BACKGROUND_DELIMITER), "must include background delimiter");
  assert.match(b1.text, /Owner says:\n@Gamma 准备测试计划/);

  // Once Beta finishes (seq 3 status='done'), next wake for Gamma from lastSeq=2 sees Beta's answer & advances seen!
  const replyBDone: BriefingMessage = { ...replyBWorking, status: "done", text: "Beta 补充了边界风险。" };
  const triggerC2: BriefingMessage = {
    id: "m5",
    seq: 5,
    author_kind: "owner",
    author_id: "owner",
    author_label: "Owner",
    kind: "message",
    text: "@Gamma 综合更新一下",
    mentions: ["c"],
    status: "done",
    meta_json: JSON.stringify({ woke: ["c"] }),
  };
  const b2 = buildBriefing({
    roomTitle: "发布作战室",
    me: "c",
    lastSeq: b1.seen,
    rows: [replyBDone, triggerC, triggerC2],
    trigger: triggerC2,
    agentLabel,
  });
  assert.equal(b2.watermarkLocked, false);
  assert.equal(b2.seen, 5, "watermark advances past seq 3 once Beta finishes");
  assert.match(b2.text, /Beta 补充了边界风险/);

  // Scenario B: > 100 earlier rows & > 2,000 char row -> explicit omission & truncation notices
  const manyRows: BriefingMessage[] = [];
  for (let i = 1; i <= MAX_BRIEFING_ROWS + 7; i++) {
    manyRows.push({
      id: `bulk_${i}`,
      seq: i,
      author_kind: "owner",
      author_id: "owner",
      author_label: "Owner",
      kind: "message",
      text: i === MAX_BRIEFING_ROWS + 7 ? "x".repeat(MAX_BRIEFING_ROW_CHARS + 350) : `msg ${i}`,
      mentions: [],
      status: "done",
    });
  }
  const latestTrigger: BriefingMessage = {
    id: "bulk_trig",
    seq: MAX_BRIEFING_ROWS + 8,
    author_kind: "owner",
    author_id: "owner",
    author_label: "Owner",
    kind: "message",
    text: "请总结",
    mentions: ["a"],
    status: "done",
  };
  manyRows.push(latestTrigger);
  const bBulk = buildBriefing({
    roomTitle: "长对话房间",
    me: "a",
    lastSeq: 0,
    rows: manyRows,
    trigger: latestTrigger,
    agentLabel,
  });
  assert.equal(bBulk.omittedCount, 7);
  assert.match(bBulk.text, /7 earlier messages omitted, seq 1–7/);
  assert.match(bBulk.text, /omitted 350 chars, seq 107/);
  assert.equal(bBulk.seen, MAX_BRIEFING_ROWS + 8);
});

test("RoomService: CRUD, parallel across participants, serial per participant, and end-to-end watermark lock", async () => {
  const gateA = deferred<void>();
  const gateB = deferred<void>();
  const started: string[] = [];
  const events: string[] = [];
  const receivedBriefings: Array<{ agent: string; text: string; seen: number; locked: boolean }> = [];

  const { db, service } = await setupRoomEnv({
    onWakeParticipant: async (ctx) => {
      const id = ctx.participant.agent_id;
      started.push(`${id}:${ctx.trigger.text}`);
      receivedBriefings.push({
        agent: id,
        text: ctx.briefing.text,
        seen: ctx.briefing.seen,
        locked: ctx.briefing.watermarkLocked,
      });
      events.push(`start:${id}:${ctx.trigger.seq}`);
      if (id === "a" && ctx.trigger.text.includes("第一轮")) await gateA.promise;
      if (id === "b" && ctx.trigger.text.includes("第一轮")) await gateB.promise;
      events.push(`end:${id}:${ctx.trigger.seq}`);
      return { text: `${id} 回复了（含秘密过滤 ${SECRET}）`, session_ref: `sess-${id}` };
    },
  });

  try {
    const room = service.createRoom({
      title: `架构评审室 ${SECRET}`,
      goal: "定稿 API 设计",
      steward_id: "a",
      participants: [
        { agent_id: "a", kind: "main", label: "Alpha" },
        { agent_id: "b", kind: "specialist", label: "Beta", specialist_id: "arch" },
      ],
    });
    assert.ok(!room.title.includes(SECRET), "room title must be redacted");
    assert.equal(room.wake_budget, 5);
    assert.equal(room.participants.length, 2);

    // Check change_log emitted `room`
    const cl = db.one<{ n: number }>("SELECT COUNT(*) AS n FROM change_log WHERE entity = 'room' AND ref = ?", room.id);
    assert.ok((cl?.n ?? 0) >= 1, "must emit room to change_log");

    // Patch room & add/remove member CRUD
    const patched = service.patchRoom(room.id, { goal: "定稿 API 与测试计划" });
    assert.equal(patched.goal, "定稿 API 与测试计划");
    service.addMember(room.id, { agent_id: "c", kind: "node_agent", label: "Gamma", node_id: "local", agent_type: "claude" });
    assert.equal(service.mustRoom(room.id).participants.length, 3);
    service.removeMember(room.id, "c");
    assert.equal(service.mustRoom(room.id).participants.length, 2);

    // 1. Post message mentioning BOTH @Alpha and @Beta -> MUST run in parallel!
    const post1 = await service.postMessage(room.id, { text: "@Alpha @Beta 第一轮讨论" });
    assert.deepEqual(post1.woken, ["a", "b"]);
    assert.equal(post1.route_reason, "mentions");

    // Wait microtasks until both A and B have started concurrently before either finishes
    for (let i = 0; i < 30 && started.length < 2; i++) await new Promise((r) => setTimeout(r, 5));
    assert.equal(started.length, 2, "Alpha and Beta must start in parallel across separate per-participant chains");
    assert.equal(service.isBusy(room.id, "a"), true);
    assert.equal(service.isBusy(room.id, "b"), true);

    // 2. While A is still busy, queue a second message to @Alpha -> MUST run serially AFTER A's first reply!
    const post2 = await service.postMessage(room.id, { text: "@Alpha 第二轮追问" });
    assert.equal(post2.queued, true, "second message to busy participant must report queued=true");
    assert.deepEqual(post2.woken, ["a"]);

    // Release ONLY Alpha; Beta stays in-flight!
    gateA.resolve();
    for (let i = 0; i < 40 && receivedBriefings.filter((x) => x.agent === "a").length < 2; i++) {
      await new Promise((r) => setTimeout(r, 5));
    }

    // Verify Alpha ran first turn completely BEFORE starting second turn (serial per participant)
    const alphaEvents = events.filter((e) => e.includes(":a:"));
    assert.equal(alphaEvents.length, 4);
    assert.ok(alphaEvents[0]!.startsWith("start:a:"));
    assert.ok(alphaEvents[1]!.startsWith("end:a:"));
    assert.ok(alphaEvents[2]!.startsWith("start:a:"));
    assert.ok(alphaEvents[3]!.startsWith("end:a:"));

    // Verify watermark lock: during Alpha's 2nd turn, Beta's reply was still `working`, so Alpha's briefing locked watermark!
    const alpha2Briefing = receivedBriefings.filter((x) => x.agent === "a")[1]!;
    assert.equal(alpha2Briefing.locked, true, "Alpha's 2nd briefing must lock watermark while Beta is working");
    assert.match(alpha2Briefing.text, /- Beta is still answering/);

    // Now finish Beta, wait idle, then wake Alpha a 3rd time -> Alpha MUST now receive Beta's completed reply!
    gateB.resolve();
    await service.idle();

    await service.postMessage(room.id, { text: "@Alpha 第三轮汇总" });
    await service.idle();
    const alpha3Briefing = receivedBriefings.filter((x) => x.agent === "a")[2]!;
    assert.equal(alpha3Briefing.locked, false);
    assert.match(alpha3Briefing.text, /Beta: b 回复了/);
    assert.ok(!alpha3Briefing.text.includes(SECRET), "stored reply text must be redacted");

    // Verify participant session_ref persisted
    const refreshed = service.mustRoom(room.id);
    assert.equal(refreshed.participants.find((p) => p.agent_id === "a")?.session_ref, "sess-a");
    assert.equal(refreshed.participants.find((p) => p.agent_id === "a")?.status, "idle");
  } finally {
    db.close();
  }
});

test("RoomService: WAKE_BUDGET anti-loop guard (5th warning, 6th capped, owner resets budget)", async () => {
  const wokeCalls: Array<{ agent: string; text: string }> = [];
  const { db, service } = await setupRoomEnv({
    onWakeParticipant: async (ctx) => {
      wokeCalls.push({ agent: ctx.participant.agent_id, text: ctx.trigger.text });
      return `ack from ${ctx.participant.agent_id}`;
    },
  });

  try {
    const room = service.createRoom({
      title: "防死循环预算测试",
      steward_id: "a",
      participants: [
        { agent_id: "a", kind: "main", label: "Alpha" },
        { agent_id: "b", kind: "specialist", label: "Beta", specialist_id: "arch" },
      ],
    });

    // Root owner message starts a fresh budget of 5
    await service.postMessage(room.id, { text: "@Alpha 开始协作" });
    await service.idle();
    assert.equal(wokeCalls.length, 1);

    // Mentions 1..4 -> wake normally
    for (let i = 1; i <= 4; i++) {
      const from = i % 2 === 1 ? "a" : "b";
      const to = i % 2 === 1 ? "Beta" : "Alpha";
      const res = service.mention({ roomId: room.id, fromAgentId: from, targets: [to], text: `接力第 ${i} 棒` });
      assert.equal(res.ok, true);
      assert.equal(res.verdict, "wake");
      assert.equal(res.woken.length, 1);
      await service.idle();
    }
    assert.equal(wokeCalls.length, 5);

    // Mention 5 -> wakes AND appends budget-final system warning!
    const m5 = service.mention({ roomId: room.id, fromAgentId: "a", targets: ["Beta"], text: "接力第 5 棒" });
    assert.equal(m5.verdict, "wake_last");
    assert.deepEqual(m5.woken, ["b"]);
    assert.match(m5.text, /最后一次/);
    await service.idle();
    assert.equal(wokeCalls.length, 6);

    const msgsAfter5 = service.listMessages(room.id, { limit: 50 }).messages;
    assert.ok(
      msgsAfter5.some((m) => m.author_kind === "system" && m.text.includes("5/5")),
      "5th wake must append a budget-final system warning message",
    );

    // Mention 6 -> CAPPED! Message written to timeline, wakes NOBODY!
    const m6 = service.mention({ roomId: room.id, fromAgentId: "b", targets: ["Alpha"], text: "接力第 6 棒（应被拦截）" });
    assert.equal(m6.ok, true);
    assert.equal(m6.verdict, "capped");
    assert.deepEqual(m6.woken, []);
    await service.idle();
    assert.equal(wokeCalls.length, 6, "6th mention must NOT wake anyone");

    const msgsAfter6 = service.listMessages(room.id, { limit: 50 }).messages;
    assert.ok(msgsAfter6.some((m) => m.text.includes("接力第 6 棒")), "capped mention still appears in timeline");

    // Owner speaks again -> resets budget cleanly!
    await service.postMessage(room.id, { text: "@Alpha 继续下一阶段" });
    await service.idle();
    assert.equal(wokeCalls.length, 7);

    const mAfterOwner = service.mention({ roomId: room.id, fromAgentId: "a", targets: ["Beta"], text: "新预算第一棒" });
    assert.equal(mAfterOwner.verdict, "wake");
    assert.deepEqual(mAfterOwner.woken, ["b"]);
    await service.idle();
    assert.equal(wokeCalls.length, 8);
  } finally {
    db.close();
  }
});

test("RoomService: anchored mid-turn steer (into_message_id / mode='steer') routes into active reply and falls back when finished", async () => {
  const turnGate = deferred<void>();
  const turnReady = deferred<void>();
  const steeredPayloads: string[] = [];
  let wakeCount = 0;

  const { db, service } = await setupRoomEnv({
    onWakeParticipant: async (ctx) => {
      wakeCount++;
      if (wakeCount === 1) {
        ctx.onSteer((briefingText) => {
          steeredPayloads.push(briefingText);
        });
        turnReady.resolve();
        await turnGate.promise;
        return `完成主轮次（收到 ${steeredPayloads.length} 条中途插话）`;
      }
      return `新轮次回复：${ctx.trigger.text}`;
    },
  });

  try {
    const room = service.createRoom({
      title: "中途插话测试",
      steward_id: "a",
      participants: [{ agent_id: "a", kind: "main", label: "Alpha" }],
    });

    const p1 = await service.postMessage(room.id, { text: "写一份迁移方案" });
    await turnReady.promise;

    // Anchored mid-turn steer targeting p1.message.id while Alpha is actively running
    const steerRes = await service.postMessage(room.id, {
      text: "补充约束：必须零停机",
      mode: "steer",
      into_message_id: p1.message.id,
    });
    assert.equal(steerRes.steered, true, "steer must join active turn");
    assert.equal(steerRes.queued, false);
    assert.equal(steeredPayloads.length, 1);
    assert.match(steeredPayloads[0]!, /补充约束：必须零停机/);
    assert.equal(wakeCount, 1, "mid-turn steer must not spawn a duplicate turn");

    // Finish active turn
    turnGate.resolve();
    await service.idle();

    // Now target message is already finished -> into_message_id falls back cleanly to normal queued reply!
    const lateSteer = await service.postMessage(room.id, {
      text: "顺便加个回滚步骤",
      mode: "steer",
      into_message_id: p1.message.id,
    });
    assert.equal(lateSteer.steered, false);
    await service.idle();
    assert.equal(wakeCount, 2, "post-completion steer falls back to a fresh reply turn");
  } finally {
    db.close();
  }
});

test("RoomService + room_* tools: Room ↔ Task bidirectional channel (Eta #1079) and tool permissions", async () => {
  const wokeByTask: string[] = [];
  const { h, db, service } = await setupRoomEnv({
    onWakeParticipant: async (ctx) => {
      wokeByTask.push(`${ctx.participant.agent_id}:${ctx.trigger.kind}:${ctx.trigger.task_id}`);
      return "已收到任务进展";
    },
  });
  setRoomRuntime(service);

  const makeCtx = (src: string, lane: string): ToolCtx => {
    const run_id = `r_rm_${Date.now()}_${Math.random().toString(36).slice(2, 6)}`;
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
      turn: { channel: "client", surface: "client", lane },
      replies: 0,
    };
  };

  try {
    const room = service.createRoom({
      title: "前后端联调室",
      goal: "完成 War Room 与 DAG 联调",
      repo: "/tmp/demo-repo",
      steward_id: "main",
      wake_budget: 2,
      participants: [
        { agent_id: "main", kind: "main", label: "主助手" },
        { agent_id: "specialist:qa", kind: "specialist", label: "质检官", specialist_id: "qa" },
      ],
    });

    // Record decisions via room_decision tool
    const typedCtx = makeCtx("owner@client", `room:${room.id}`);
    const decOut = await callTool(
      toolNamed("room_decision")!,
      { title: "协议约定", decision: `全部采用 erasable TypeScript ${SECRET}`, rationale: "兼容 Node 24 直接运行" },
      typedCtx,
    );
    assert.match(decOut, /已记录作战室决议/);
    assert.ok(!decOut.includes(SECRET));

    // Read-only Room context snapshot for task prompt injection
    const taskCtx = service.roomContextForTask(room.id)!;
    assert.equal(taskCtx.room_id, room.id);
    assert.equal(taskCtx.decisions.length, 1);
    assert.equal(taskCtx.members.length, 2);
    assert.match(taskCtx.promptBlock, /War Room Context \(Read-Only\)/);
    assert.match(taskCtx.promptBlock, /协议约定/);
    assert.ok(!taskCtx.promptBlock.includes(SECRET), "roomContextForTask must redact secrets");

    // Task completion posts back into room under cross-boundary wake budget (budget = 2)
    await service.postMessage(room.id, { text: "开始执行两个子任务" });
    await service.idle();

    const u1 = service.postTaskUpdate(room.id, "t1", "子任务 t1 已完工", ["质检官"]);
    assert.equal(u1.verdict, "wake");
    assert.deepEqual(u1.woken, ["specialist:qa"]);
    await service.idle();

    const u2 = service.postTaskUpdate(room.id, "t2", "子任务 t2 已完工", ["质检官"]);
    assert.equal(u2.verdict, "wake_last");
    assert.deepEqual(u2.woken, ["specialist:qa"]);
    await service.idle();

    // 3rd cross-boundary task update exceeds wake_budget=2 -> written to timeline, wakes nobody!
    const u3 = service.postTaskUpdate(room.id, "t3", "子任务 t3 已完工", ["质检官"]);
    assert.equal(u3.verdict, "capped");
    assert.deepEqual(u3.woken, []);
    await service.idle();

    assert.equal(wokeByTask.filter((x) => x.includes("task_card")).length, 2);

    // room_escalate records owner escalation without burning wakes
    const escOut = await callTool(
      toolNamed("room_escalate")!,
      { summary: "预算耗尽且存在方案分歧", reason: "等待用户拍板", urgency: "high", task_id: "t3" },
      typedCtx,
    );
    assert.match(escOut, /已向作战室用户提交升级请示/);

    // Permission check: `others` column is hard-denied on all room_* tools
    const othersCtx = makeCtx("other@feishu:chat", "feishu:group:oc_demo");
    for (const name of ["room_mention", "room_decision", "room_escalate"] as const) {
      const res = await callTool(toolNamed(name)!, { room_id: room.id, decision: "x", summary: "x", targets: ["main"], message: "x" }, othersCtx);
      assert.match(res, /^error:/, `${name} must be denied for others column`);
    }
  } finally {
    setRoomRuntime(undefined);
    db.close();
  }
});
