// Wave 1-C pure-additive KB 1.0 protocol contract tests (schemas, routes, entities, privacy, codecs, bounds).
import { test } from "node:test";
import assert from "node:assert/strict";
import { z } from "zod";
import { ENTITY_DATA, ENTITY_NAMES } from "../api/entities.ts";
import { MemoryKbQueryQuery } from "../api/itself.ts";
import * as apiKb from "../api/kb.ts";
import { PRIVACY } from "../api/ledgers.ts";
import { SearchQuery, SearchScope } from "../api/search.ts";
import { WRITES } from "../api/write.ts";
import * as nodeKb from "../node/kb.ts";
import { BlobPut } from "../node/v1.ts";
import { ENTITIES, ROUTES, SCHEMAS } from "../schemas.ts";

const SHA64 = "a".repeat(64);
const SHA64_B = "b".repeat(64);

test("Wave 1-C schemas, routes, entities, WRITES, and PRIVACY are fully registered", () => {
  for (const [k, v] of Object.entries(apiKb)) {
    if (v instanceof z.ZodType) {
      assert.equal(SCHEMAS[`api.kb.${k}`], v, `api.kb.${k} registered`);
    }
  }
  for (const key of [
    "node.kb.capability",
    "node.kb.query",
    "node.kb.query.res",
    "node.kb.l3_result_item",
    "node.kb.l3_batch_response",
    "node.kb.apply_meta",
    "node.kb.apply_meta.res",
    "node.kb.apply_l3",
    "node.kb.apply_l3.res",
    "node.kb.notify",
    "node.kb.notify.res",
    "node.kb.missing_blobs",
    "node.kb.missing_blobs.res",
    "node.kb.commit_blob",
    "node.kb.commit_blob.res",
    "node.kb.delta_upsert_item",
    "node.kb.push_delta",
    "node.kb.push_delta.res",
    "node.kb.render_preview",
    "node.kb.render_preview.res",
    "entity.kb_doc",
    "entity.wiki_entity",
  ]) {
    assert.ok(SCHEMAS[key], `SCHEMAS[${key}] exists`);
  }

  for (const route of [
    "GET /api/v1/kb/docs",
    "GET /api/v1/kb/doc",
    "POST /api/v1/kb/doc-meta",
    "GET /api/v1/kb/original",
    "POST /node/v1/kb/apply-meta",
    "POST /node/v1/kb/apply-l3",
    "POST /node/v1/kb/notify",
    "POST /node/v1/kb/render-preview",
  ]) {
    assert.ok(ROUTES.includes(route), `ROUTES includes ${route}`);
  }

  assert.deepEqual(WRITES["POST /api/v1/kb/doc-meta"], { kind: "confirmed" });
  assert.ok(ENTITY_NAMES.includes("kb_doc"));
  assert.ok(ENTITY_NAMES.includes("wiki_entity"));
  assert.ok(ENTITIES.includes("kb_doc"));
  assert.ok(ENTITIES.includes("wiki_entity"));
  assert.equal(SCHEMAS["entity.kb_doc"], ENTITY_DATA.kb_doc);
  assert.equal(SCHEMAS["entity.wiki_entity"], ENTITY_DATA.wiki_entity);
  assert.equal(PRIVACY.kb_doc, "row");
  assert.equal(PRIVACY.wiki_entity, "row");
});

test("query codecs are string-safe for Req.query and allow `/` `%` CJK in query artifact_id", () => {
  const qDocs = apiKb.KbDocsQuery.parse({
    entity_id: "ent:project/alpha-1",
    domain: "work:acme",
    doc_class: "tech_spec",
    lifecycle: "all",
    inbox: "1",
    grouped: "0",
    sort: "mtime",
    limit: "50",
  });
  assert.equal(qDocs.limit, 50);
  assert.equal(qDocs.inbox, "1");
  assert.equal(apiKb.KbDocsQuery.safeParse({ limit: "201" }).success, false);
  assert.equal(apiKb.KbDocsQuery.safeParse({ inbox: "yes" }).success, false);

  const complexId = "art:file:work/2026/架构方案 100%定稿.md";
  assert.equal(apiKb.KbDocQuery.parse({ artifact_id: complexId }).artifact_id, complexId);

  const qOrig = apiKb.KbOriginalQuery.parse({
    artifact_id: complexId,
    sha: SHA64,
    offset: "1024",
    len: "65536",
    decompress: "true",
  });
  assert.equal(qOrig.offset, 1024);
  assert.equal(qOrig.len, 65536);
  assert.equal(apiKb.KbOriginalQuery.safeParse({ artifact_id: "a", sha: "not-hex" }).success, false);
  assert.equal(apiKb.KbOriginalQuery.safeParse({ artifact_id: "a", offset: "-1" }).success, false);
});

test("MemoryKbQueryQuery & SearchQuery extensions are pure-additive and preserve existing maxLength", () => {
  // Never narrow or widen existing artifact_id maxLength=240
  assert.equal(MemoryKbQueryQuery.safeParse({ tool: "kb_outline", artifact_id: "x".repeat(240) }).success, true);
  assert.equal(MemoryKbQueryQuery.safeParse({ tool: "kb_outline", artifact_id: "x".repeat(241) }).success, false);

  const parsed = MemoryKbQueryQuery.parse({
    tool: "kb_search",
    q: "protocol",
    chunk_id: "12",
    entity_id: "ent:repo:aurora",
    include_legacy: "1",
    include_superseded: true,
    include_drafts: "false",
  });
  assert.equal(parsed.chunk_id, 12);
  assert.equal(parsed.include_legacy, "1");
  assert.equal(parsed.include_superseded, true);

  assert.equal(SearchScope.parse("kb"), "kb");
  const sq = SearchQuery.parse({ q: "aurora", scope: "kb", include_legacy: "1", limit: "25" });
  assert.equal(sq.scope, "kb");
  assert.equal(sq.include_legacy, "1");
  assert.equal(sq.limit, 25);
});

test("Node KB schemas enforce caps (notify <= 200, L3 <= 12 / 60, remember_rule pattern >= 3) and additive BlobPut/KbCapability", () => {
  assert.equal(
    nodeKb.KbApplyMetaReq.safeParse({
      artifact_id: "art:1",
      remember_rule: { match_field: "path_prefix", pattern: " / " },
    }).success,
    false,
    "short/root patterns like '/' must be rejected",
  );
  assert.equal(
    nodeKb.KbApplyMetaReq.safeParse({
      artifact_id: "art:1",
      entity_id: "ent:alpha",
      doc_class: "decision_final",
      pin_canonical: true,
      remember_rule: { match_field: "path_prefix", pattern: "/docs/alpha" },
    }).success,
    true,
  );

  const sampleDocEv = {
    id: "art:1",
    entity_id: "ent:alpha",
    domain: "work:acme",
    title: "Architecture",
    doc_class: "tech_spec" as const,
    lifecycle_status: "canonical" as const,
    doc_family_id: "fam:abc",
    inbox_state: "none" as const,
    vault_status: "stored" as const,
    version_label: "v2",
    version_count: 2,
    mtime: 1_700_000_000_000,
    ts: 1_700_000_000_100,
  };
  const sampleWikiEv = {
    id: "ent:alpha",
    path: "projects/alpha.md",
    title: "Alpha",
    visibility: "work" as const,
    compiled_at: "2026-12-07T10:00:00Z",
    dirty: false,
    commit_sha: "abc1234",
    ts: 1_700_000_000_100,
  };

  assert.equal(apiKb.WikiEntityEvent.parse(sampleWikiEv).id, "ent:alpha");
  assert.equal(nodeKb.KbNotifyReq.safeParse({ docs: [sampleDocEv], entities: [sampleWikiEv] }).success, true);
  assert.equal(
    nodeKb.KbNotifyReq.safeParse({ docs: Array.from({ length: 201 }, (_, i) => ({ ...sampleDocEv, id: `art:${i}` })) }).success,
    false,
    "notify docs cap is 200",
  );
  assert.equal(
    nodeKb.KbNotifyReq.safeParse({ entities: Array.from({ length: 201 }, (_, i) => ({ ...sampleWikiEv, id: `ent:${i}` })) }).success,
    false,
    "notify entities cap is 200",
  );

  assert.equal(
    nodeKb.L3BatchResponse.safeParse({
      items: Array.from({ length: 13 }, (_, i) => ({
        index: (i % 12) + 1,
        entity_id: null,
        doc_class: "research_ref",
        confidence: 0.5,
        reason: "ok",
      })),
    }).success,
    false,
    "L3BatchResponse capped at 12",
  );

  // Additive optional fields on KbCapability and BlobPut preserve backward compatibility
  const capOld = nodeKb.KbCapability.parse({
    version: "0.5.0",
    ready: true,
    artifacts: 10,
    entities: 2,
    claims: 1,
    lastIngestAt: "",
    tools: [...nodeKb.KB_TOOLS],
  });
  assert.equal(capOld.vault_ready, undefined);
  const capNew = nodeKb.KbCapability.parse({
    ...capOld,
    vault_ready: true,
    canonical_artifacts: 8,
    inbox_pending: 2,
  });
  assert.equal(capNew.vault_ready, true);
  assert.equal(capNew.canonical_artifacts, 8);
  assert.equal(capNew.inbox_pending, 2);

  assert.equal(BlobPut.safeParse({ sha: SHA64, offset: 0, data_b64: "QQ==", total: 1 }).success, true);
  assert.equal(
    BlobPut.safeParse({
      sha: SHA64,
      offset: 0,
      data_b64: "QQ==",
      total: 1,
      vault_key: `work/${SHA64_B.slice(0, 2)}/${SHA64_B}`,
      original_sha256: SHA64_B,
      payload_encoding: "identity",
    }).success,
    true,
  );
  assert.equal(
    BlobPut.safeParse({
      sha: SHA64,
      offset: 0,
      data_b64: "QQ==",
      total: 1,
      vault_key: "invalid/key",
    }).success,
    false,
  );
});

test("Wave 4-B preview protocol contracts (KbOriginalQuery.preview, KbRenderPreviewReq/Res, VAULT_PREVIEW_KEY_RE)", () => {
  const qPdf = apiKb.KbOriginalQuery.parse({
    artifact_id: "art:file:work/deck.pptx",
    sha: SHA64,
    preview: "pdf",
  });
  assert.equal(qPdf.preview, "pdf");
  assert.equal(apiKb.KbOriginalQuery.safeParse({ artifact_id: "art:1", preview: "png" }).success, false);

  const reqOk = nodeKb.KbRenderPreviewReq.parse({
    artifact_id: "art:file:work/deck.pptx",
    sha: SHA64,
    scope: "owner",
  });
  assert.equal(reqOk.scope, "owner");
  assert.equal(nodeKb.KbRenderPreviewReq.safeParse({ artifact_id: "art:1", scope: "work_only" }).success, true);
  assert.equal(nodeKb.KbRenderPreviewReq.safeParse({ artifact_id: "art:1", sha: "bad", scope: "owner" }).success, false);

  const pubKey = `preview/${SHA64.slice(0, 2)}/${SHA64}.pdf`;
  const privKey = `personal/preview/${SHA64.slice(0, 2)}/${SHA64}.pdf`;
  assert.equal(
    nodeKb.KbRenderPreviewRes.parse({
      ok: true,
      preview_key: pubKey,
      stored_bytes: 2048,
      blob_encoding: "identity",
      cached: false,
    }).preview_key,
    pubKey,
  );
  assert.equal(
    nodeKb.KbRenderPreviewRes.parse({
      ok: true,
      preview_key: privKey,
      stored_bytes: 2148,
      blob_encoding: "aes256gcm",
      cached: true,
    }).blob_encoding,
    "aes256gcm",
  );
  assert.equal(
    nodeKb.KbRenderPreviewRes.safeParse({
      ok: true,
      preview_key: `work/${SHA64.slice(0, 2)}/${SHA64}`,
      stored_bytes: 100,
      blob_encoding: "identity",
      cached: false,
    }).success,
    false,
  );
});
