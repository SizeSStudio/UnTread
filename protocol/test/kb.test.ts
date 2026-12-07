import { test } from "node:test";
import assert from "node:assert/strict";
import { Hello } from "../node/hello.ts";
import { KB_SCOPES, KB_TOOLS, KbCapability, KbQueryReq, KbQueryRes } from "../node/kb.ts";
import { MemoryKbStatusRes } from "../api/itself.ts";
import { ROUTES, SCHEMAS } from "../schemas.ts";

test("KB_TOOLS & KB_SCOPES contracts validate cleanly and reject unknown tools/scopes", () => {
  assert.equal(KB_TOOLS.length, 11);
  assert.deepEqual([...KB_SCOPES], ["owner", "non_sensitive", "work_only"]);

  for (const tool of KB_TOOLS) {
    assert.ok(KbQueryReq.safeParse({ tool, scope: "work_only", args: { query: "test" }, client: "untread-hub" }).success, tool);
  }
  assert.equal(KbQueryReq.safeParse({ tool: "kb_delete", scope: "work_only" }).success, false);
  assert.equal(KbQueryReq.safeParse({ tool: "kb_search", scope: "admin" }).success, false);
  assert.equal(KbQueryReq.safeParse({ tool: "kb_search" }).success, false);

  const res = KbQueryRes.parse({
    ok: true,
    text: "hit 1",
    hitCount: 1,
    returnedTokens: 42,
    fullDocsTokens: 800,
    scope: "work_only",
    latencyMs: 3.4,
  });
  assert.equal(res.ok, true);
  assert.equal(res.scope, "work_only");
});

test("Hello.kb & MemoryKbStatusRes are strictly additive and parse with or without optional fields", () => {
  assert.ok(Hello.safeParse({ version: 1, sha: "dev", os: "darwin", agents: [], capabilities: {}, quotas: {} }).success);

  const cap = KbCapability.parse({
    version: "0.5.0",
    ready: true,
    artifacts: 120,
    entities: 18,
    claims: 24,
    events: 55,
    views: 2,
    lastIngestAt: "2026-12-01T10:00:00.000Z",
    tools: [...KB_TOOLS],
  });
  assert.ok(Hello.safeParse({ version: 1, sha: "dev", os: "darwin", agents: [], capabilities: {}, quotas: {}, kb: cap }).success);

  assert.ok(MemoryKbStatusRes.safeParse({ connected: false, nodeId: null, kb: null }).success);
  assert.ok(MemoryKbStatusRes.safeParse({ connected: true, nodeId: "local", nodeName: "本机", kb: cap }).success);
});

test("KB schemas and routes are registered for protocol-check", () => {
  for (const k of ["node.kb.capability", "node.kb.query", "node.kb.query.res", "api.itself.MemoryKbStatusRes"]) {
    assert.ok(SCHEMAS[k], k);
  }
  assert.ok(ROUTES.includes("POST /node/v1/kb/query"));
  assert.ok(ROUTES.includes("GET /api/v1/memory/kb-status"));
});
