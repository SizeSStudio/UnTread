// Wave 1-B tests: Hard Anti-Pollution Gates 1 & 2 (Spec §2.4 & §6 Acceptance Probe),
// mandatory non-canonical display prefixes, and read-only queryKbDocs / getKbDocDetail / resolveArtifactBlob.
import assert from "node:assert/strict";
import { describe, it } from "node:test";
import type { DatabaseSync } from "node:sqlite";
import { openDb } from "../src/db.ts";
import { dispatchKbTool, getKbStatus } from "../src/dispatch.ts";
import { migrateCurationV1 } from "../src/curation/migrate.ts";
import {
  browseTarget,
  getDocumentOutline,
  getEntityEvidenceBundle,
  getKbDocDetail,
  getOverview,
  getRecentDocs,
  getTimeline,
  queryClaims,
  queryKbDocs,
  readChunk,
  resolveArtifactBlob,
  searchKb,
} from "../src/query.ts";
import { cjkTokenize } from "../src/tokenize.ts";

function seedProbeCorpus(db: DatabaseSync) {
  const now = Date.now();
  db.prepare(`
    INSERT INTO entities(id, kind, domain, name, summary, aliases_json) VALUES
      ('ent:proj:alpha', 'project', 'work:main', 'Alpha Project', 'Fictional alpha project', '["Alpha"]'),
      ('ent:proj:priv', 'project', 'study:personal', 'Private Journal', 'Fictional private entity', '[]')
  `).run();

  const insArt = db.prepare(`
    INSERT INTO artifacts(
      id, kind, category, domain, entity_id, mount_id, uri, title, summary, mtime, bytes, parsed_chars,
      headings_json, sensitivity, blob_key, blob_sha256, blob_encoding, blob_bytes, original_bytes, blob_mime, vault_status
    ) VALUES (?, ?, ?, ?, ?, 'docs', ?, ?, ?, ?, 400, 400, '["Overview"]', ?, ?, ?, ?, 400, 400, ?, ?)
  `);
  const insChunk = db.prepare(
    "INSERT INTO chunks(artifact_id, domain, entity_id, ord, heading, raw_text, est_tokens) VALUES (?, ?, ?, 0, 'Overview', ?, 40)",
  );
  const insFts = db.prepare("INSERT INTO chunks_fts(rowid, heading_tok, body_tok) VALUES (?, ?, ?)");

  const add = (o: {
    id: string;
    kind?: string;
    category?: string;
    domain?: string;
    entityId?: string | null;
    uri: string;
    title: string;
    body: string;
    mtime?: number;
    sensitivity?: string;
    blobKey?: string;
    blobSha?: string;
    blobEncoding?: string;
    mime?: string;
    vaultStatus?: string;
  }) => {
    const dom = o.domain ?? "work:main";
    const ent = o.entityId === undefined ? "ent:proj:alpha" : o.entityId;
    const sens = o.sensitivity ?? (dom === "study:personal" ? "private_self" : "public_work");
    insArt.run(
      o.id,
      o.kind ?? "markdown",
      o.category ?? "wiki_note",
      dom,
      ent,
      o.uri,
      o.title,
      o.body.slice(0, 80),
      o.mtime ?? now,
      sens,
      o.blobKey ?? "",
      o.blobSha ?? "",
      o.blobEncoding ?? "identity",
      o.mime ?? "text/markdown",
      o.vaultStatus ?? "none",
    );
    const r = insChunk.run(o.id, dom, ent, o.body);
    insFts.run(Number(r.lastInsertRowid), cjkTokenize(`${o.title} Overview`), cjkTokenize(o.body));
  };

  const sha1 = "1".repeat(64);
  const sha2 = "2".repeat(64);
  const sha3 = "3".repeat(64);

  // Spec §6 Wave 1-B Acceptance Probe Matrix:
  // 方案v1_final.md (111), 方案v2.md (222), archive/old.md (333), drafts/spec_draft.md (444),
  // 2026_Q1_汇报.pptx + 2026_Q2_汇报.pptx, 2026-01-10_发票.pdf + 2026-02-10_发票.pdf, 方案.pptx + 方案.pdf
  add({
    id: "art:docs:方案v1_final.md",
    uri: "/tmp/fictional/docs/方案v1_final.md",
    title: "方案 v1 终版",
    body: "SHARED_GATE_TOKEN TOKEN_111 stale v1 final specification details",
    mtime: now - 10_000,
    blobKey: `work/11/${sha1}`,
    blobSha: sha1,
    vaultStatus: "stored",
  });
  add({
    id: "art:docs:方案v2.md",
    uri: "/tmp/fictional/docs/方案v2.md",
    title: "方案 v2 现行版",
    body: "SHARED_GATE_TOKEN TOKEN_222 authoritative canonical v2 specification details",
    mtime: now - 5_000,
    blobKey: `work/22/${sha2}`,
    blobSha: sha2,
    vaultStatus: "stored",
  });
  add({
    id: "art:docs:archive/old.md",
    category: "archive",
    domain: "work:main",
    uri: "/tmp/fictional/docs/archive/old.md",
    title: "历史旧文档",
    body: "SHARED_GATE_TOKEN TOKEN_333 legacy archived content that must never pollute",
    mtime: now - 20_000,
    blobKey: `work/33/${sha3}`,
    blobSha: sha3,
    vaultStatus: "stored",
  });
  add({
    id: "art:docs:drafts/spec_draft.md",
    uri: "/tmp/fictional/docs/drafts/spec_draft.md",
    title: "方案草稿",
    body: "SHARED_GATE_TOKEN TOKEN_444 work in progress draft content",
    mtime: now - 3_000,
  });
  add({
    id: "art:docs:2026_Q1_汇报.pptx",
    kind: "pptx",
    category: "office_doc",
    uri: "/tmp/fictional/docs/2026_Q1_汇报.pptx",
    title: "2026 Q1 汇报",
    body: "QUARTERLY_TOKEN Q1 metrics",
    mtime: now - 30_000,
  });
  add({
    id: "art:docs:2026_Q2_汇报.pptx",
    kind: "pptx",
    category: "office_doc",
    uri: "/tmp/fictional/docs/2026_Q2_汇报.pptx",
    title: "2026 Q2 汇报",
    body: "QUARTERLY_TOKEN Q2 metrics",
    mtime: now - 25_000,
  });
  add({
    id: "art:docs:2026-01-10_发票.pdf",
    kind: "pdf",
    category: "office_doc",
    uri: "/tmp/fictional/docs/2026-01-10_发票.pdf",
    title: "2026-01-10 发票",
    body: "INVOICE_TOKEN Jan invoice",
    mtime: now - 40_000,
  });
  add({
    id: "art:docs:2026-02-10_发票.pdf",
    kind: "pdf",
    category: "office_doc",
    uri: "/tmp/fictional/docs/2026-02-10_发票.pdf",
    title: "2026-02-10 发票",
    body: "INVOICE_TOKEN Feb invoice",
    mtime: now - 35_000,
  });
  add({
    id: "art:docs:方案.pptx",
    kind: "pptx",
    category: "office_doc",
    uri: "/tmp/fictional/docs/方案.pptx",
    title: "方案演示",
    body: "EXPORT_PAIR_TOKEN pptx deck source",
    mtime: now - 4_000,
  });
  add({
    id: "art:docs:方案.pdf",
    kind: "pdf",
    category: "office_doc",
    uri: "/tmp/fictional/docs/方案.pdf",
    title: "方案演示 PDF",
    body: "EXPORT_PAIR_TOKEN pdf export copy",
    mtime: now - 3_500,
  });
  // Private & Feishu chat/DM/mail artifacts for Gate 1 exclusion test
  add({
    id: "art:online:feishu:chat:1",
    kind: "feishu_chat",
    category: "online_source",
    uri: "feishu://chat/1",
    title: "Alpha Group Chat",
    body: "CHAT_NOISE_TOKEN casual chat discussion",
    mtime: now - 2_000,
  });
  add({
    id: "art:online:feishu:dm:1",
    kind: "feishu_dm",
    category: "online_source",
    uri: "feishu://dm/1",
    title: "Private DM",
    body: "DM_SECRET_TOKEN private dm",
    sensitivity: "private_self",
    mtime: now - 1_500,
  });
  add({
    id: "art:docs:unassigned.md",
    entityId: null,
    uri: "/tmp/fictional/inbox/unassigned.md",
    title: "Unassigned Inbox Doc",
    body: "INBOX_PENDING_TOKEN needs classification",
    mtime: now - 1_000,
  });

  // Claims & events tied to canonical, superseded, legacy, and draft docs
  const insClaim = db.prepare(`
    INSERT INTO claims(claim_key, domain, entity_id, topic, text, status, source_artifact, doc_date, sensitivity)
    VALUES (?, 'work:main', 'ent:proj:alpha', 'GATE_CLAIM', ?, 'active', ?, '2026-06-01', 'public_work')
  `);
  insClaim.run("ck:canon", "CLAIM_222_CANONICAL", "art:docs:方案v2.md");
  insClaim.run("ck:sup", "CLAIM_111_SUPERSEDED", "art:docs:方案v1_final.md");
  insClaim.run("ck:leg", "CLAIM_333_LEGACY", "art:docs:archive/old.md");
  insClaim.run("ck:drf", "CLAIM_444_DRAFT", "art:docs:drafts/spec_draft.md");

  const insEv = db.prepare(`
    INSERT INTO events(event_key, kind, domain, entity_id, ts, agent, summary, artifact_id, decision_cues, sensitivity)
    VALUES (?, 'decision', 'work:main', 'ent:proj:alpha', ?, 'human', ?, ?, 1, 'public_work')
  `);
  insEv.run("ev:canon", "2026-06-02 10:00", "EVENT_222_CANONICAL", "art:docs:方案v2.md");
  insEv.run("ev:sup", "2026-06-02 09:00", "EVENT_111_SUPERSEDED", "art:docs:方案v1_final.md");
  insEv.run("ev:leg", "2026-06-02 08:00", "EVENT_333_LEGACY", "art:docs:archive/old.md");
  insEv.run("ev:drf", "2026-06-02 07:00", "EVENT_444_DRAFT", "art:docs:drafts/spec_draft.md");

  // Graph edges linking canonical v2 to legacy, superseded, and draft docs (to verify relatedNodes Gate 2!)
  db.prepare("INSERT INTO graph_edges(src, dst, rel, weight) VALUES ('art:docs:方案v2.md', 'art:docs:archive/old.md', 'links_to', 1.0)").run();
  db.prepare("INSERT INTO graph_edges(src, dst, rel, weight) VALUES ('art:docs:方案v2.md', 'art:docs:方案v1_final.md', 'links_to', 1.0)").run();
  db.prepare("INSERT INTO graph_edges(src, dst, rel, weight) VALUES ('art:docs:方案v2.md', 'art:docs:drafts/spec_draft.md', 'links_to', 1.0)").run();
  db.prepare("INSERT INTO graph_edges(src, dst, rel, weight) VALUES ('art:docs:方案v2.md', 'art:docs:2026_Q2_汇报.pptx', 'links_to', 1.0)").run();

  // Historical in-place version on art:docs:方案v2.md
  const shaOldRev = "9".repeat(64);
  db.prepare(`
    INSERT INTO artifact_versions(
      artifact_id, version_no, blob_key, blob_sha256, blob_encoding, blob_bytes, original_bytes, mtime, title, pinned, created_at
    ) VALUES ('art:docs:方案v2.md', 1, ?, ?, 'gzip', 220, 450, ?, '方案 v2 初版', 0, '2026-06-01T00:00:00Z')
  `).run(`work/99/${shaOldRev}`, shaOldRev, now - 8_000);

  migrateCurationV1(db);
  return { sha1, sha2, sha3, shaOldRev };
}

describe("Wave 1-B: Hard Anti-Pollution Gate 1 (getEntityEvidenceBundle & kb_evidence_bundle)", () => {
  it("returns strictly canonical non-private non-chat/DM/mail docs, claims, and events even if caller passes include_legacy", () => {
    const db = openDb(":memory:");
    try {
      seedProbeCorpus(db);

      const bundle = getEntityEvidenceBundle(db, "ent:proj:alpha", "work_only");
      assert.equal(bundle.entity?.id, "ent:proj:alpha");
      assert.ok(bundle.docs.length > 0);
      for (const d of bundle.docs) {
        assert.equal(d.lifecycle_status, "canonical");
        assert.notEqual(d.kind, "feishu_chat");
        assert.notEqual(d.kind, "feishu_dm");
        assert.notEqual(d.kind, "feishu_mail");
      }
      const docIds = bundle.docs.map((d) => d.artifact_id);
      assert.ok(docIds.includes("art:docs:方案v2.md"), "canonical v2 must be included");
      assert.ok(docIds.includes("art:docs:2026_Q1_汇报.pptx") && docIds.includes("art:docs:2026_Q2_汇报.pptx"));
      assert.ok(docIds.includes("art:docs:2026-01-10_发票.pdf") && docIds.includes("art:docs:2026-02-10_发票.pdf"));
      assert.ok(docIds.includes("art:docs:方案.pptx") && docIds.includes("art:docs:方案.pdf"));
      assert.ok(!docIds.includes("art:docs:方案v1_final.md"), "superseded v1_final MUST be excluded");
      assert.ok(!docIds.includes("art:docs:archive/old.md"), "legacy archive MUST be excluded");
      assert.ok(!docIds.includes("art:docs:drafts/spec_draft.md"), "draft MUST be excluded");
      assert.ok(!docIds.includes("art:online:feishu:chat:1"), "feishu_chat MUST be excluded");
      assert.ok(!docIds.includes("art:online:feishu:dm:1"), "feishu_dm MUST be excluded");

      // Claims & events also strictly canonical
      assert.deepEqual(bundle.claims.map((c) => c.text), ["CLAIM_222_CANONICAL"]);
      assert.deepEqual(bundle.events.map((e) => e.summary), ["EVENT_222_CANONICAL"]);

      // Dispatch tool ignores include_legacy / include_superseded / include_drafts
      const viaTool = dispatchKbTool(
        db,
        "kb_evidence_bundle",
        { entity_id: "ent:proj:alpha", include_legacy: true, include_superseded: true, include_drafts: true },
        { scope: "owner", readOnly: true },
      );
      assert.equal(viaTool.ok, true);
      assert.ok(viaTool.text.includes("TOKEN_222"));
      assert.ok(!viaTool.text.includes("TOKEN_111"));
      assert.ok(!viaTool.text.includes("TOKEN_333"));
      assert.ok(!viaTool.text.includes("TOKEN_444"));
      assert.ok(!viaTool.text.includes("DM_SECRET_TOKEN"));
      assert.ok(!viaTool.text.includes("CHAT_NOISE_TOKEN"));

      // Private entity returns empty bundle
      assert.equal(getEntityEvidenceBundle(db, "ent:proj:priv", "owner").entity, null);
    } finally {
      db.close();
    }
  });
});

describe("Wave 1-B: Hard Anti-Pollution Gate 2 (all 6 queries, relatedNodes, outline/readChunk & forced prefixes)", () => {
  it("excludes legacy/superseded/draft by default across searchKb(+relatedNodes), browseTarget, getRecentDocs, getOverview, queryClaims, getTimeline and prefixes explicit opt-ins", () => {
    const db = openDb(":memory:");
    try {
      seedProbeCorpus(db);

      // 1. Default searchKb returns ONLY canonical v2 (222), 0 hits for 111/333/444, AND relatedNodes excludes non-canonical links!
      const defaultSearch = searchKb(db, "SHARED_GATE_TOKEN", { scope: "owner" });
      assert.deepEqual(defaultSearch.hits.map((h) => h.artifact_id), ["art:docs:方案v2.md"]);
      const relIds = defaultSearch.relatedNodes.map((n) => n.id);
      assert.ok(relIds.includes("art:docs:2026_Q2_汇报.pptx"), "canonical relatedNode should remain visible");
      assert.ok(!relIds.includes("art:docs:archive/old.md"), "legacy relatedNode MUST be filtered out");
      assert.ok(!relIds.includes("art:docs:方案v1_final.md"), "superseded relatedNode MUST be filtered out");
      assert.ok(!relIds.includes("art:docs:drafts/spec_draft.md"), "draft relatedNode MUST be filtered out");

      // 2. Explicit include_legacy + include_superseded + include_drafts returns all 4 with mandatory prefixes in kb_search
      const optInSearch = dispatchKbTool(
        db,
        "kb_search",
        { query: "SHARED_GATE_TOKEN", include_legacy: true, include_superseded: true, include_drafts: true },
        { scope: "owner", readOnly: true },
      );
      assert.equal(optInSearch.ok, true);
      assert.equal(optInSearch.hitCount, 4);
      assert.ok(optInSearch.text.includes("[LEGACY / 历史归档] "));
      assert.ok(optInSearch.text.includes("[旧版 · 已由「方案 v2 现行版」替代] "));
      assert.ok(optInSearch.text.includes("[草稿 / 未定稿] "));

      // 3. browseTarget default excludes non-canonical; opt-in includes & prefixes
      const browseDef = browseTarget(db, "ent:proj:alpha", "owner");
      assert.ok(browseDef.artifacts.every((a) => a.lifecycle_status === "canonical"));
      assert.deepEqual(browseDef.claims.map((c) => c.text), ["CLAIM_222_CANONICAL"]);
      assert.deepEqual(browseDef.events.map((e) => e.summary), ["EVENT_222_CANONICAL"]);

      const browseOpt = dispatchKbTool(
        db,
        "kb_browse",
        { target: "ent:proj:alpha", include_legacy: true, include_superseded: true, include_drafts: true },
        { scope: "owner", readOnly: true },
      );
      assert.ok(browseOpt.text.includes("[LEGACY / 历史归档] "));
      assert.ok(browseOpt.text.includes("[旧版 · 已由「方案 v2 现行版」替代] "));
      assert.ok(browseOpt.text.includes("[草稿 / 未定稿] "));

      // 4. getRecentDocs default excludes non-canonical; opt-in includes & prefixes
      const recDef = getRecentDocs(db, { days: 30, scope: "owner" });
      assert.ok(recDef.rows.every((r) => r.lifecycle_status === "canonical"));
      const recOpt = dispatchKbTool(
        db,
        "kb_recent",
        { days: 30, include_legacy: true, include_superseded: true, include_drafts: true },
        { scope: "owner", readOnly: true },
      );
      assert.ok(recOpt.text.includes("[LEGACY / 历史归档] "));
      assert.ok(recOpt.text.includes("[旧版 · 已由「方案 v2 现行版」替代] "));
      assert.ok(recOpt.text.includes("[草稿 / 未定稿] "));

      // 5. getOverview counts only canonical by default, grows when opt-in flags set
      const ovDef = getOverview(db, "owner");
      const ovAll = getOverview(db, "owner", undefined, {
        includeLegacy: true,
        includeSuperseded: true,
        includeDrafts: true,
      });
      const workDef = ovDef.domains.find((d) => d.domain === "work:main")!;
      const workAll = ovAll.domains.find((d) => d.domain === "work:main")!;
      assert.equal(workAll.artifacts, workDef.artifacts + 3);
      assert.equal(workDef.claims, 1);
      assert.equal(workAll.claims, 4);

      // 6. queryClaims & getTimeline default exclude non-canonical-sourced rows
      assert.deepEqual(queryClaims(db, "GATE_CLAIM", true, { scope: "owner" }).map((c) => c.text), ["CLAIM_222_CANONICAL"]);
      assert.equal(
        queryClaims(db, "GATE_CLAIM", true, {
          scope: "owner",
          includeLegacy: true,
          includeSuperseded: true,
          includeDrafts: true,
        }).length,
        4,
      );

      assert.deepEqual(getTimeline(db, { scope: "owner" }).items.map((e) => e.summary), ["EVENT_222_CANONICAL"]);
      assert.equal(
        getTimeline(db, { scope: "owner", includeLegacy: true, includeSuperseded: true, includeDrafts: true }).total,
        4,
      );

      // 7. getDocumentOutline & readChunk return lifecycle metadata and inject mandatory prefixes on non-canonical docs
      const supOutline = getDocumentOutline(db, "art:docs:方案v1_final.md", "owner");
      assert.equal(supOutline.lifecycle_status, "superseded");
      assert.equal(supOutline.superseded_by, "art:docs:方案v2.md");
      assert.equal(supOutline.canonical_title, "方案 v2 现行版");
      assert.ok(supOutline.markdown.includes("[旧版 · 已由「方案 v2 现行版」替代] "));

      const legChunk = readChunk(db, "art:docs:archive/old.md", undefined, "owner");
      assert.equal(legChunk.lifecycle_status, "legacy");
      assert.ok(legChunk.markdown.includes("[LEGACY / 历史归档] "));

      const draftChunk = dispatchKbTool(
        db,
        "kb_read_chunk",
        { artifact_id: "art:docs:drafts/spec_draft.md" },
        { scope: "owner", readOnly: true },
      );
      assert.ok(draftChunk.text.includes("[草稿 / 未定稿] "));

      // 8. getKbStatus populates Wave 1 curation counters cleanly
      const status = getKbStatus(db);
      assert.equal(status.canonical_artifacts, workDef.artifacts);
      assert.equal(status.inbox_pending, 1);
      assert.equal(status.vault_ready, true);
    } finally {
      db.close();
    }
  });
});

describe("Wave 1-B: Read-only queryKbDocs, getKbDocDetail & hardened resolveArtifactBlob", () => {
  it("queryKbDocs supports counts before tab filter, grouped family folding, and deterministic cursor pagination across mtime/title/class", () => {
    const db = openDb(":memory:");
    try {
      seedProbeCorpus(db);

      // Default: lifecycle=canonical, grouped=true
      const def = queryKbDocs(db, { entityId: "ent:proj:alpha", scope: "owner" });
      assert.equal(def.counts.superseded, 1);
      assert.equal(def.counts.legacy, 1);
      assert.equal(def.counts.draft, 1);
      assert.equal(def.total, def.counts.canonical);
      assert.ok(def.items.every((i) => i.lifecycle_status === "canonical"));
      const v2Item = def.items.find((i) => i.id === "art:docs:方案v2.md")!;
      assert.equal(v2Item.version_count, 3, "2 family siblings + 1 extra in-place revision = 3");

      // lifecycle="all" with grouped=true folds v1_final behind v2 while grouped=false shows both
      const allGrouped = queryKbDocs(db, { entityId: "ent:proj:alpha", lifecycle: "all", grouped: true, scope: "owner" });
      const allFlat = queryKbDocs(db, { entityId: "ent:proj:alpha", lifecycle: "all", grouped: false, scope: "owner" });
      assert.equal(allFlat.total, allGrouped.total + 1);
      assert.ok(!allGrouped.items.some((i) => i.id === "art:docs:方案v1_final.md"));
      assert.ok(allFlat.items.some((i) => i.id === "art:docs:方案v1_final.md"));

      // Inbox filter finds unassigned doc
      const inbox = queryKbDocs(db, { inbox: true, scope: "owner" });
      assert.deepEqual(inbox.items.map((i) => i.id), ["art:docs:unassigned.md"]);

      // Cursor pagination across all 3 sort orders returns exact full set with zero duplicates or skips
      for (const sort of ["mtime", "title", "class"] as const) {
        const collected: string[] = [];
        let cursor: string | undefined;
        let expectedTotal = -1;
        for (let guard = 0; guard < 20; guard++) {
          const page = queryKbDocs(db, {
            entityId: "ent:proj:alpha",
            lifecycle: "all",
            grouped: false,
            sort,
            limit: 3,
            cursor,
            scope: "owner",
          });
          if (expectedTotal === -1) expectedTotal = page.total;
          assert.equal(page.total, expectedTotal);
          collected.push(...page.items.map((i) => i.id));
          if (!page.next_cursor) break;
          cursor = page.next_cursor;
        }
        assert.equal(collected.length, expectedTotal, `sort=${sort} paginated count must equal total`);
        assert.equal(new Set(collected).size, expectedTotal, `sort=${sort} must have zero duplicate IDs across pages`);
      }
    } finally {
      db.close();
    }
  });

  it("getKbDocDetail returns outline, in_place & family_sibling versions, same_source_export relations, and vault metadata", () => {
    const db = openDb(":memory:");
    try {
      seedProbeCorpus(db);

      const detail = getKbDocDetail(db, "art:docs:方案v2.md", "work_only");
      assert.ok(detail);
      assert.equal(detail.doc.id, "art:docs:方案v2.md");
      assert.equal(detail.outline.length, 1);
      assert.ok(detail.preview_text.includes("TOKEN_222"));
      assert.ok(detail.versions.some((v) => v.source === "in_place" && v.version_no === 1));
      assert.ok(detail.versions.some((v) => v.source === "family_sibling" && v.artifact_id === "art:docs:方案v1_final.md"));
      assert.ok(detail.relations.family_and_exports.some((e) => e.rel_type === "same_family" && e.id === "art:docs:方案v1_final.md"));
      assert.equal(detail.vault.stored, true);

      const pptxDetail = getKbDocDetail(db, "art:docs:方案.pptx", "work_only");
      assert.ok(pptxDetail);
      assert.ok(
        pptxDetail.relations.family_and_exports.some((e) => e.rel_type === "same_source_export" && e.id === "art:docs:方案.pdf"),
      );

      // Private DM hidden from work_only
      assert.equal(getKbDocDetail(db, "art:online:feishu:dm:1", "work_only"), null);
    } finally {
      db.close();
    }
  });

  it("resolveArtifactBlob resolves current/version/family_sibling cleanly and guards empty doc_family_id & sensitivity", () => {
    const db = openDb(":memory:");
    try {
      const { sha1, sha2, shaOldRev } = seedProbeCorpus(db);

      // Match (1): current sha
      const m1 = resolveArtifactBlob(db, "art:docs:方案v2.md", { sha: sha2, scope: "work_only" });
      assert.ok(m1);
      assert.equal(m1.matched_source, "current");
      assert.equal(m1.blob_key, `work/22/${sha2}`);
      assert.equal(m1.lifecycle_status, "canonical");

      // Match (2): historical artifact_versions row (uses version's blob_encoding/blob_bytes/original_bytes/title)
      const m2 = resolveArtifactBlob(db, "art:docs:方案v2.md", { sha: shaOldRev, scope: "work_only" });
      assert.ok(m2);
      assert.equal(m2.matched_source, "version");
      assert.equal(m2.blob_key, `work/99/${shaOldRev}`);
      assert.equal(m2.blob_encoding, "gzip");
      assert.equal(m2.blob_bytes, 220);
      assert.equal(m2.original_bytes, 450);
      assert.equal(m2.title, "方案 v2 初版");
      assert.equal(m2.lifecycle_status, "superseded");

      // Match (3): family sibling (uses sibling's id/title/blob_key/lifecycle)
      const m3 = resolveArtifactBlob(db, "art:docs:方案v2.md", { sha: sha1, scope: "work_only" });
      assert.ok(m3);
      assert.equal(m3.matched_source, "family_sibling");
      assert.equal(m3.artifact_id, "art:docs:方案v1_final.md");
      assert.equal(m3.blob_key, `work/11/${sha1}`);
      assert.equal(m3.lifecycle_status, "superseded");

      // Unrelated sha returns null (404)
      assert.equal(resolveArtifactBlob(db, "art:docs:方案v2.md", { sha: "f".repeat(64), scope: "owner" }), null);

      // Empty doc_family_id guard: two unmigrated docs with doc_family_id = '' MUST NEVER cross-match!
      const shaEmptyA = "d".repeat(64);
      const shaEmptyB = "e".repeat(64);
      db.prepare(`
        INSERT INTO artifacts(id, kind, category, domain, mount_id, uri, title, sensitivity, doc_family_id, blob_key, blob_sha256, vault_status)
        VALUES
          ('art:empty:a', 'markdown', 'wiki_note', 'work:main', 'm', '/tmp/ea.md', 'Empty A', 'public_work', '', ?, ?, 'stored'),
          ('art:empty:b', 'markdown', 'wiki_note', 'work:main', 'm', '/tmp/eb.md', 'Empty B', 'public_work', '', ?, ?, 'stored')
      `).run(`work/dd/${shaEmptyA}`, shaEmptyA, `work/ee/${shaEmptyB}`, shaEmptyB);
      assert.equal(
        resolveArtifactBlob(db, "art:empty:a", { sha: shaEmptyB, scope: "owner", isOwnerClient: true }),
        null,
        "empty doc_family_id MUST NEVER match another artifact's sha",
      );

      // Mixed-sensitivity family guard: non-owner client cannot fetch a private_self sibling through a public_work doc
      const shaPrivSib = "a".repeat(64);
      const v2Fam = (
        db.prepare("SELECT doc_family_id FROM artifacts WHERE id = 'art:docs:方案v2.md'").get() as { doc_family_id: string }
      ).doc_family_id;
      db.prepare(`
        INSERT INTO artifacts(id, kind, category, domain, mount_id, uri, title, sensitivity, doc_family_id, blob_key, blob_sha256, blob_encoding, vault_status)
        VALUES ('art:priv:sib', 'markdown', 'wiki_note', 'work:main', 'm', '/tmp/ps.md', 'Priv Sib', 'private_self', ?, ?, ?, 'aes256gcm', 'stored')
      `).run(v2Fam, `personal/aa/${shaPrivSib}`, shaPrivSib);
      assert.equal(
        resolveArtifactBlob(db, "art:docs:方案v2.md", { sha: shaPrivSib, scope: "owner", isOwnerClient: false }),
        null,
        "cross-sensitivity sibling lookup MUST be denied when isOwnerClient !== true",
      );
      const ownerMatch = resolveArtifactBlob(db, "art:docs:方案v2.md", {
        sha: shaPrivSib,
        scope: "owner",
        isOwnerClient: true,
      });
      assert.ok(ownerMatch);
      assert.equal(ownerMatch.sensitivity, "private_self");
      assert.equal(ownerMatch.blob_encoding, "aes256gcm");
    } finally {
      db.close();
    }
  });
});
