// Wave 2-A/2-B pure-additive Layer 1 Entity Wiki protocol contract tests.
import { test } from "node:test";
import assert from "node:assert/strict";
import { z } from "zod";
import * as apiWiki from "../api/wiki.ts";
import { WRITES } from "../api/write.ts";
import { ENTITIES, ROUTES, SCHEMAS } from "../schemas.ts";

test("Wave 2 wiki schemas, routes, and WRITES entries are registered cleanly", () => {
  for (const [k, v] of Object.entries(apiWiki)) {
    if (v instanceof z.ZodType) {
      assert.equal(SCHEMAS[`api.wiki.${k}`], v, `api.wiki.${k} registered`);
    }
  }

  for (const route of [
    "GET /api/v1/wiki/entities",
    "GET /api/v1/wiki/entity",
    "POST /api/v1/wiki/curate",
    "POST /api/v1/wiki/compile",
  ]) {
    assert.ok(ROUTES.includes(route), `ROUTES includes ${route}`);
  }

  assert.deepEqual(WRITES["POST /api/v1/wiki/curate"], { kind: "locked", locked: true });
  assert.deepEqual(WRITES["POST /api/v1/wiki/compile"], { kind: "confirmed" });
  assert.ok(ENTITIES.includes("wiki_entity"));
});

test("wiki query codecs are string-safe and allow complex entity_id with `:`, `/`, `%`, CJK in query/body", () => {
  const qList = apiWiki.WikiEntitiesQuery.parse({
    domain: "work:acme",
    kind: "project",
    include_studies: "1",
    q: "Aurora",
  });
  assert.equal(qList.include_studies, "1");
  assert.equal(apiWiki.WikiEntitiesQuery.safeParse({ include_studies: "yes" }).success, false);

  const complexId = "ent:project:acme/网关 100%";
  assert.equal(apiWiki.WikiEntityQuery.parse({ entity_id: complexId }).entity_id, complexId);
  assert.equal(apiWiki.WikiEntityQuery.safeParse({ entity_id: "" }).success, false);
  assert.equal(apiWiki.WikiEntityQuery.safeParse({ entity_id: "x".repeat(241) }).success, false);
});

test("wiki response, curate, and compile schemas enforce exact Rev 3 bounds and shapes", () => {
  const card = apiWiki.WikiEntityCard.parse({
    id: "ent:aurora",
    kind: "project",
    domain: "work:acme",
    name: "Aurora",
    path: "projects/aurora.md",
    visibility: "work",
    exists: true,
    dirty: false,
    compiled_at: "2026-12-07T12:00:00.000Z",
    commit_sha: "abc1234",
    canonical_doc_count: 5,
    last_doc_mtime: 1_700_000_000_000,
  });
  assert.equal(card.id, "ent:aurora");

  const listRes = apiWiki.WikiEntitiesRes.parse({
    seq: 12,
    entities: [card],
    inbox_pending: 3,
  });
  assert.equal(listRes.entities.length, 1);

  const entityRes = apiWiki.WikiEntityRes.parse({
    seq: 13,
    entity: card,
    path: "projects/aurora.md",
    exists: true,
    zone_a: "- 核心决定：单写者架构。",
    zone_b: "当前状态正常 [art:doc1]。",
    raw_md: "---\nmanaged_by: wiki-compiler\n---\n",
    hash: "0123456789abcdef",
    commit_sha: "abc1234",
    compiled_at: "2026-12-07T12:00:00.000Z",
    matters: [{ id: "10", title: "Aurora 发布", status: "active", domain: "work" }],
    doc_counts: { canonical: 5, draft: 1, superseded: 2, legacy: 3, inbox_pending: 0 },
  });
  assert.equal(entityRes.entity.id, "ent:aurora");

  // Curate request caps: zone_a <= 16_000, reason <= 200
  assert.equal(
    apiWiki.WikiCurateReq.safeParse({
      entity_id: "ent:aurora",
      zone_a: "a".repeat(16_000),
      hash: "0123456789abcdef",
      reason: "更新拍板",
    }).success,
    true,
  );
  assert.equal(
    apiWiki.WikiCurateReq.safeParse({
      entity_id: "ent:aurora",
      zone_a: "a".repeat(16_001),
    }).success,
    false,
  );

  const curateRes = apiWiki.WikiCurateRes.parse({
    ok: true,
    seq: 14,
    path: "projects/aurora.md",
    hash: "fedcba9876543210",
    commit_sha: "def5678",
  });
  assert.equal(curateRes.ok, true);

  assert.equal(apiWiki.WikiCompileReq.safeParse({}).success, true);
  assert.equal(apiWiki.WikiCompileReq.safeParse({ entity_id: "ent:aurora", force: true }).success, true);

  const compileRes = apiWiki.WikiCompileRes.parse({
    ok: true,
    seq: 15,
    compiled: [
      { entity_id: "ent:aurora", path: "projects/aurora.md", commit_sha: "1122334" },
      { entity_id: "ent:beta", path: "projects/beta.md", commit_sha: null, skipped_reason: "no_canonical_docs" },
    ],
    budget_used_tokens: 1850,
  });
  assert.equal(compileRes.compiled.length, 2);
});
