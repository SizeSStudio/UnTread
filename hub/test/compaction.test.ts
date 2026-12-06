// Compaction ceiling, deterministic digest, Pi JSONL transcript self-repair, and PiRunner compact() tests.
// Fictional data only.
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import * as pi from "@earendil-works/pi-coding-agent";
import { tempHome } from "./helpers.ts";
import { w1dHome } from "./w1d-helpers.ts";
import { fakeLlm } from "./fake-llm.ts";
import { openDb } from "../src/db/db.ts";
import { startProxy, issueToken, revokeRun } from "../src/proxy.ts";
import { PiRunner } from "../src/runner/pi.ts";
import {
  DEFAULT_MAX_CONTEXT_TOKENS,
  deterministicDigest,
  dropToolPairs,
  fitCompactionSettings,
  maxMinFairAllocations,
  shouldCompact,
  toolResultShare,
  UNTRUSTED_SUMMARY_NOTE,
  type CompactionMessage,
} from "../src/runner/compaction.ts";
import {
  describeRepair,
  INTERRUPTED_TOOL_RESULT,
  isTranscript400Error,
  repairSessionJsonl,
} from "../src/runner/transcript-repair.ts";

/** Build a minimal PNG header (IHDR) with arbitrary width × height for header-only dimension testing. */
function makePngHeaderBase64(width: number, height: number): string {
  const buf = Buffer.alloc(33);
  Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]).copy(buf, 0);
  buf.writeUInt32BE(13, 8);
  buf.write("IHDR", 12, "ascii");
  buf.writeUInt32BE(width, 16);
  buf.writeUInt32BE(height, 20);
  return buf.toString("base64");
}

test("shouldCompact enforces 64k window-independent ceiling and fitCompactionSettings clamps on model downshift", () => {
  assert.equal(DEFAULT_MAX_CONTEXT_TOKENS, 64_000);
  // 1M-window model still compacts past 64k ceiling
  assert.equal(shouldCompact(64_000, 1_000_000), false);
  assert.equal(shouldCompact(64_001, 1_000_000), true);
  // Small window compacts at window - reserve even when under 64k ceiling
  assert.equal(shouldCompact(17_000, 32_000), true);
  assert.equal(shouldCompact(15_000, 32_000), false);
  // Missing window still honors ceiling
  assert.equal(shouldCompact(70_000, undefined), true);
  // Custom ceiling override & disabled setting
  assert.equal(shouldCompact(45_000, 1_000_000, 40_000), true);
  assert.equal(shouldCompact(90_000, 1_000_000, { enabled: false, reserveTokens: 16_384, keepRecentTokens: 20_000 }), false);

  // Model downshift clamp: keepRecentTokens clamped to floor(window / 3) when window <= keepRecentTokens
  const base = { enabled: true, reserveTokens: 16_384, keepRecentTokens: 20_000, maxContextTokens: 64_000 };
  assert.equal(fitCompactionSettings(base, { contextWindow: 128_000 }).keepRecentTokens, 20_000);
  assert.equal(fitCompactionSettings(base, { contextWindow: 16_000 }).keepRecentTokens, 5_333);
  assert.equal(fitCompactionSettings(base, { contextWindow: 20_000 }).keepRecentTokens, 6_666);
});

test("dropToolPairs prunes complete pairs at >= 25% share without splitting incomplete pairs", () => {
  // Below 25% (1 of 5 = 20%): untouched
  const lowNoise: CompactionMessage[] = [
    { role: "user", content: "q1" },
    { role: "assistant", content: [{ type: "toolCall", id: "c1", name: "read", arguments: {} }] },
    { role: "toolResult", toolCallId: "c1", content: [{ type: "text", text: "ok" }] },
    { role: "assistant", content: [{ type: "text", text: "a1" }] },
    { role: "user", content: "q2" },
  ];
  assert.equal(toolResultShare(lowNoise), 20);
  assert.equal(dropToolPairs(lowNoise).length, 5);

  // At/above 25% (1 of 4 = 25%): drops complete pair (c1), keeps assistant with unanswered call (c2)
  const highNoise: CompactionMessage[] = [
    { role: "user", content: "q1" },
    { role: "assistant", content: [{ type: "toolCall", id: "c1", name: "read", arguments: {} }] },
    { role: "toolResult", toolCallId: "c1", content: [{ type: "text", text: "huge tool noise" }] },
    { role: "assistant", content: [{ type: "toolCall", id: "c2", name: "edit", arguments: {} }] },
  ];
  assert.equal(toolResultShare(highNoise), 25);
  const pruned = dropToolPairs(highNoise);
  assert.equal(pruned.length, 2);
  assert.equal(pruned[0]!.role, "user");
  assert.equal(pruned[1]!.role, "assistant");
});

test("maxMinFairAllocations redistributes spare budget upward and deterministicDigest never returns empty", () => {
  // Small messages (10, 20) get full size; remaining 100 - 30 = 70 splits fairly (35, 35)
  assert.deepEqual(maxMinFairAllocations([10, 500, 20, 400], 100), [10, 35, 20, 35]);
  assert.deepEqual(maxMinFairAllocations([], 100), []);

  // Empty input still returns non-empty untrusted note
  assert.equal(deterministicDigest([]), UNTRUSTED_SUMMARY_NOTE);

  // Tight budget across many large messages falls back to newest messages and never returns empty
  const many: CompactionMessage[] = Array.from({ length: 40 }, (_, i) => ({
    role: i % 2 === 0 ? "user" : "assistant",
    content: `message-${i}-` + "x".repeat(800),
  }));
  const digest = deterministicDigest(many, 500);
  assert.ok(digest.startsWith(UNTRUSTED_SUMMARY_NOTE));
  assert.ok(digest.length > UNTRUSTED_SUMMARY_NOTE.length);
  assert.ok(digest.includes("message-39"), "newest messages must be preserved under tight budget");
});

test("repairSessionJsonl fixes orphaned toolResults, unanswered toolCalls, bad/oversized images, and malformed lines atomically", () => {
  const h = tempHome("pi-transcript-repair");
  mkdirSync(h.pi, { recursive: true });
  const file = join(h.pi, "broken-session.jsonl");
  const validPng = makePngHeaderBase64(640, 480);
  const giantPng = makePngHeaderBase64(1280, 9000);

  const lines = [
    JSON.stringify({ type: "session", version: 3, id: "sess-1", timestamp: "2026-12-01T00:00:00.000Z", cwd: h.pi }),
    // Valid user turn
    JSON.stringify({ type: "message", id: "e1", parentId: null, timestamp: "2026-12-01T00:00:01.000Z", message: { role: "user", content: [{ type: "text", text: "hi" }], timestamp: 1 } }),
    // Orphaned toolResult with no preceding assistant call -> DROP
    JSON.stringify({ type: "message", id: "e2", parentId: "e1", timestamp: "2026-12-01T00:00:02.000Z", message: { role: "toolResult", toolCallId: "orphan_1", toolName: "bash", content: [{ type: "text", text: "stale" }], isError: false, timestamp: 2 } }),
    // Assistant with 2 calls: call_a answered (with oversized PNG + valid PNG), call_b unanswered -> PAD call_b + DEGRADE giant PNG
    JSON.stringify({
      type: "message", id: "e3", parentId: "e2", timestamp: "2026-12-01T00:00:03.000Z",
      message: {
        role: "assistant",
        content: [
          { type: "toolCall", id: "call_a", name: "read", arguments: { path: "shot.png" } },
          { type: "toolCall", id: "call_b", name: "bash", arguments: { cmd: "ls" } },
        ],
        stopReason: "toolUse",
        timestamp: 3,
      },
    }),
    JSON.stringify({
      type: "message", id: "e4", parentId: "e3", timestamp: "2026-12-01T00:00:04.000Z",
      message: {
        role: "toolResult", toolCallId: "call_a", toolName: "read", isError: false, timestamp: 4,
        content: [
          { type: "image", data: giantPng, mimeType: "image/png" },
          { type: "image", data: validPng, mimeType: "image/png" },
          { type: "image", data: "!!!not-base64!!!", mimeType: "image/png" },
        ],
      },
    }),
    // Next user turn closes e3's scope (so call_b must be padded before e5)
    JSON.stringify({ type: "message", id: "e5", parentId: "e4", timestamp: "2026-12-01T00:00:05.000Z", message: { role: "user", content: [{ type: "text", text: "next" }], timestamp: 5 } }),
    // Trailing assistant call at EOF without result -> PAD call_eof
    JSON.stringify({
      type: "message", id: "e6", parentId: "e5", timestamp: "2026-12-01T00:00:06.000Z",
      message: { role: "assistant", content: [{ type: "toolCall", id: "call_eof", name: "write", arguments: {} }], stopReason: "toolUse", timestamp: 6 },
    }),
    // Half-written trailing JSON line from process crash -> DROP
    '{"type":"message","id":"e7","broken":',
  ];
  writeFileSync(file, lines.join("\n") + "\n", "utf8");

  const rep = repairSessionJsonl(file);
  assert.ok(rep, "broken file must produce repair report");
  assert.equal(rep.droppedMalformedLines, 1);
  assert.deepEqual(rep.droppedResults.map((r) => r.toolCallId), ["orphan_1"]);
  assert.deepEqual(rep.paddedCalls.map((r) => r.toolCallId), ["call_b", "call_eof"]);
  assert.equal(rep.degradedImages.length, 2, "giant PNG and bad base64 degraded, valid 640x480 PNG kept");
  assert.match(describeRepair(rep), /orphaned toolResult/);
  assert.match(describeRepair(rep), /unanswered toolCall/);
  assert.match(describeRepair(rep), /degraded 2 image/);

  // Second pass on the repaired file must be a strict no-op (undefined)
  assert.equal(repairSessionJsonl(file), undefined);

  // Real Pi SessionManager opens and projects the repaired file cleanly
  const sm = pi.SessionManager.open(file, h.pi);
  const msgs = sm.buildSessionProjection().messages as CompactionMessage[];
  assert.equal(msgs.some((m) => m.toolCallId === "orphan_1"), false);
  const padB = msgs.find((m) => m.role === "toolResult" && m.toolCallId === "call_b");
  const padEof = msgs.find((m) => m.role === "toolResult" && m.toolCallId === "call_eof");
  assert.ok(padB && padEof);
  assert.equal((padB.content as Array<{ text: string }>)[0]!.text, INTERRUPTED_TOOL_RESULT);
  assert.equal((padEof.content as Array<{ text: string }>)[0]!.text, INTERRUPTED_TOOL_RESULT);
  const callARes = msgs.find((m) => m.role === "toolResult" && m.toolCallId === "call_a")!;
  const callAContent = callARes.content as Array<{ type: string; text?: string; data?: string }>;
  assert.equal(callAContent[0]!.type, "text");
  assert.match(callAContent[0]!.text ?? "", /1280x9000/);
  assert.equal(callAContent[1]!.type, "image", "valid 640x480 PNG stays intact");
  assert.equal(callAContent[2]!.type, "text");

  assert.equal(isTranscript400Error("HTTP 400 An assistant message with 'tool_calls' must be followed by tool messages"), true);
  assert.equal(isTranscript400Error("503 service unavailable"), false);
});

test("PiRunner repairs broken JSONL on open, tracks getContextUsage, and supports manual compact() with deterministic fallback", async () => {
  const llm = await fakeLlm(() => ({ text: "修好后一切正常。" }));
  const h = await w1dHome("pi-compact", { port: llm.port });
  const db = openDb(h.db);
  const proxy = await startProxy(db, h.blobs, 0);
  const proxyBase = `http://127.0.0.1:${(proxy.address() as { port: number }).port}/llm`;
  const runner = new PiRunner(h.pi, proxyBase);

  try {
    // Seed a Pi session JSONL with an unanswered toolCall at EOF + normal prior messages
    const sessFile = join(runner.dirs.sessions, "broken-open.jsonl");
    writeFileSync(
      sessFile,
      [
        JSON.stringify({ type: "session", version: 3, id: "s-open-1", timestamp: "2026-12-01T00:00:00.000Z", cwd: runner.dirs.cwd }),
        JSON.stringify({ type: "message", id: "m1", parentId: null, timestamp: "2026-12-01T00:00:01.000Z", message: { role: "user", content: [{ type: "text", text: "第一句：" + "甲".repeat(400) }], timestamp: 1 } }),
        JSON.stringify({
          type: "message", id: "m2", parentId: "m1", timestamp: "2026-12-01T00:00:02.000Z",
          message: {
            role: "assistant",
            api: "anthropic-messages",
            provider: "sbot",
            model: "sbot-chat",
            usage: { input: 100, output: 20, cacheRead: 0, cacheWrite: 0, totalTokens: 120, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 } },
            content: [{ type: "toolCall", id: "c_lost", name: "memory_read", arguments: { path: "a" } }],
            stopReason: "toolUse",
            timestamp: 2,
          },
        }),
      ].join("\n") + "\n",
      "utf8",
    );

    db.run("INSERT INTO runs(id, lane, session_key, role, tier, status, started) VALUES ('r_cmp1', 'client:main', 'client:main', 'main', 'chat', 'running', ?)", Date.now());
    const tok = issueToken(db, { run_id: "r_cmp1", tier: "chat", requester: "main" });
    const res = await runner.run({
      lane: "client:main",
      role: "main",
      tier: "chat",
      session_ref: sessFile,
      system: "SOUL",
      input: "继续",
      tools: [],
      ctx: {
        db, h, run_id: "r_cmp1", lane: "client:main", src: "owner@client", col: "typed",
        turn: { channel: "client", surface: "client", lane: "client:main", src: "owner@client" },
        replies: 0,
      },
      token: tok,
      signal: new AbortController().signal,
      onItem: () => {},
    });
    revokeRun(db, "r_cmp1");
    assert.equal(res.stop, "done", res.error ?? "expected done");
    assert.equal(res.output, "修好后一切正常。");
    assert.ok(readFileSync(sessFile, "utf8").includes(INTERRUPTED_TOOL_RESULT), "PiRunner must repair JSONL before opening");

    const usage = runner.getContextUsage("client:main");
    assert.ok(usage && usage.source === "pi" && usage.window && usage.window > 0);
    assert.ok(usage.used !== null && usage.used > 0);

    // Manual compact without token -> deterministic fallback appends valid Pi compaction entry and never crashes
    const cmp = await runner.compact("client:main", "focus on tasks", { sessionRef: sessFile });
    assert.equal(cmp.ok, true);
    assert.equal(cmp.compacted, true);
    assert.equal(cmp.fallback, "deterministic");
    assert.ok(cmp.summary && cmp.summary.startsWith(UNTRUSTED_SUMMARY_NOTE));
    assert.ok(readFileSync(sessFile, "utf8").includes('"type":"compaction"'));
  } finally {
    await new Promise<void>((r) => proxy.close(() => r()));
    proxy.closeAllConnections();
    await llm.close();
    db.close();
  }
});
