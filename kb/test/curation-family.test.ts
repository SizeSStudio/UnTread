// Wave 1-B tests: 8 semantic doc_class rules, doc_family_id normalizer, anti-false-merge invariants,
// and cross-format `same_source_export` preservation (.pptx + .pdf both canonical).
import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { openDb } from "../src/db.ts";
import { classifyDocClassL2 } from "../src/curation/doc-class.ts";
import {
  computeFamilyMeta,
  formatGroupForKind,
  normalizeStemAndExtractTokens,
} from "../src/curation/family.ts";
import { recomputeAllFamilies } from "../src/curation/lifecycle.ts";
import { rebuildAllDocRelations } from "../src/curation/relations.ts";
import type { KbConfig } from "../src/types.ts";

function baseMetaInput(overrides: Partial<Parameters<typeof computeFamilyMeta>[0]> = {}) {
  return {
    id: "art:docs:file.md",
    kind: "markdown",
    category: "wiki_note",
    domain: "work:main",
    entityId: "ent:proj:alpha" as string | null,
    mountId: "docs",
    sensitivity: "public_work",
    uri: "/tmp/fictional/docs/file.md",
    title: "File",
    ...overrides,
  };
}

describe("Wave 1-B: 8 semantic doc_class deterministic L2 rules", () => {
  it("classifies all 8 doc_class buckets in exact priority order and falls back to 0.55 for L3 refinement", () => {
    // 1. draft_scratch (highest priority, beats tech_spec/proposal_deck/etc.)
    assert.deepEqual(
      classifyDocClassL2({
        kind: "markdown",
        uri: "/tmp/fictional/drafts/DESIGN.md",
        title: "Design Doc",
      }).docClass,
      "draft_scratch",
    );
    assert.equal(
      classifyDocClassL2({
        kind: "pptx",
        uri: "/tmp/fictional/方案_草稿.pptx",
        title: "客户方案草稿",
      }).docClass,
      "draft_scratch",
    );
    assert.equal(
      classifyDocClassL2({
        kind: "markdown",
        uri: "/tmp/fictional/clean.md",
        title: "Clean Doc",
        lifecycleStatus: "draft",
      }).docClass,
      "draft_scratch",
    );

    // 2. code_pr
    assert.equal(
      classifyDocClassL2({ kind: "git_pr", uri: "https://example.invalid/pr/1", title: "PR #1" }).docClass,
      "code_pr",
    );
    assert.equal(
      classifyDocClassL2({ kind: "markdown", uri: "/tmp/repo/README.md", title: "Alpha" }).docClass,
      "code_pr",
    );
    assert.equal(
      classifyDocClassL2({ kind: "markdown", uri: "/tmp/repo/CHANGELOG.md", title: "Changelog" }).docClass,
      "code_pr",
    );

    // 3. comms_log
    assert.equal(
      classifyDocClassL2({ kind: "feishu_chat", uri: "feishu://chat/c1", title: "Launch Group" }).docClass,
      "comms_log",
    );
    assert.equal(
      classifyDocClassL2({ kind: "markdown", uri: "/tmp/docs/2026-04-01_周会纪要.md", title: "周会纪要" }).docClass,
      "comms_log",
    );

    // 4. data_ledger
    assert.equal(
      classifyDocClassL2({ kind: "xlsx", uri: "/tmp/docs/sheet.xlsx", title: "Sheet" }).docClass,
      "data_ledger",
    );
    assert.equal(
      classifyDocClassL2({ kind: "pdf", uri: "/tmp/docs/项目报价清单.pdf", title: "项目报价清单" }).docClass,
      "data_ledger",
    );

    // 5. decision_final
    assert.equal(
      classifyDocClassL2({ kind: "markdown", uri: "/tmp/docs/decisions.md", title: "Decisions" }).docClass,
      "decision_final",
    );
    assert.equal(
      classifyDocClassL2({ kind: "pdf", uri: "/tmp/docs/formal_contract_signed.pdf", title: "正式合同" }).docClass,
      "decision_final",
    );

    // 6. proposal_deck
    assert.equal(
      classifyDocClassL2({ kind: "pptx", uri: "/tmp/docs/overview.pptx", title: "Overview" }).docClass,
      "proposal_deck",
    );
    assert.equal(
      classifyDocClassL2({ kind: "pdf", uri: "/tmp/docs/客户方案.pdf", title: "客户方案" }).docClass,
      "proposal_deck",
    );

    // 7. tech_spec
    assert.equal(
      classifyDocClassL2({ kind: "markdown", uri: "/tmp/repo/docs/design/01-core.md", title: "Core" }).docClass,
      "tech_spec",
    );
    assert.equal(
      classifyDocClassL2({ kind: "markdown", uri: "/tmp/repo/DESIGN.md", title: "Design" }).docClass,
      "tech_spec",
    );
    assert.equal(
      classifyDocClassL2({ kind: "markdown", uri: "/tmp/docs/note.md", title: "网关架构与接口规范" }).docClass,
      "tech_spec",
    );

    // 8. research_ref (0.85 explicit vs 0.55 fallback)
    const expResearch = classifyDocClassL2({
      kind: "pdf",
      domain: "ref:external",
      uri: "/tmp/ext/paper.pdf",
      title: "Benchmark Survey",
    });
    assert.equal(expResearch.docClass, "research_ref");
    assert.equal(expResearch.confidence, 0.85);

    const fallback = classifyDocClassL2({
      kind: "markdown",
      domain: "work:main",
      uri: "/tmp/docs/misc-overview.md",
      title: "General Notes",
    });
    assert.equal(fallback.docClass, "research_ref");
    assert.equal(fallback.confidence, 0.55);
  });
});

describe("Wave 1-B: Stem normalization & version token extraction", () => {
  it("handles CJK-adjacent versions, 2-pass trailing-only explicitFinal, copies, drafts, and non-periodic dates", () => {
    const a = normalizeStemAndExtractTokens("方案v1_final");
    const b = normalizeStemAndExtractTokens("方案v2");
    const c = normalizeStemAndExtractTokens("方案_v2_final");
    const d = normalizeStemAndExtractTokens("方案_final_v2");
    const e = normalizeStemAndExtractTokens("方案_第3版");
    assert.equal(a.normStem, "方案");
    assert.equal(a.tokens.major, 1);
    assert.equal(a.tokens.explicitFinal, 1);
    assert.equal(b.normStem, "方案");
    assert.equal(b.tokens.major, 2);
    assert.equal(b.tokens.explicitFinal, 0);
    assert.equal(c.normStem, "方案");
    assert.equal(c.tokens.major, 2);
    assert.equal(c.tokens.explicitFinal, 1);
    assert.equal(d.normStem, "方案");
    assert.equal(d.tokens.major, 2);
    assert.equal(d.tokens.explicitFinal, 1);
    assert.equal(e.normStem, "方案");
    assert.equal(e.tokens.major, 3);

    const sem = normalizeStemAndExtractTokens("架构v1.10.2");
    assert.equal(sem.normStem, "架构");
    assert.equal(sem.tokens.major, 1);
    assert.equal(sem.tokens.minor, 10);
    assert.equal(sem.tokens.patch, 2);

    // 2-pass trailing-only explicitFinal MUST NEVER strip leading words
    const relNotes = normalizeStemAndExtractTokens("release_notes");
    assert.equal(relNotes.normStem, "release-notes");
    assert.equal(relNotes.tokens.explicitFinal, 0);
    const finReview = normalizeStemAndExtractTokens("final_review");
    assert.equal(finReview.normStem, "final-review");
    assert.equal(finReview.tokens.explicitFinal, 0);
    const signedAgree = normalizeStemAndExtractTokens("signed_agreement");
    assert.equal(signedAgree.normStem, "signed-agreement");
    assert.equal(signedAgree.tokens.explicitFinal, 0);

    // Copy suffixes stripped (including (1), _copy, 副本), while 4-digit year (2026) is NEVER treated as copy
    const copy1 = normalizeStemAndExtractTokens("方案 (1)");
    assert.equal(copy1.normStem, "方案");
    assert.equal(copy1.tokens.isCopy, 1);
    const copy2 = normalizeStemAndExtractTokens("beta-copy");
    assert.equal(copy2.normStem, "beta");
    assert.equal(copy2.tokens.isCopy, 1);
    const yearParen2025 = normalizeStemAndExtractTokens("年度总结(2025)");
    const yearParen2026 = normalizeStemAndExtractTokens("年度总结(2026)");
    assert.equal(yearParen2025.tokens.isCopy, 0);
    assert.equal(yearParen2026.tokens.isCopy, 0);
    assert.notEqual(yearParen2025.normStem, yearParen2026.normStem);

    // Non-periodic daily dates collapse to the same family
    const d1 = normalizeStemAndExtractTokens("2026-04-01_系统架构蓝图");
    const d2 = normalizeStemAndExtractTokens("系统架构蓝图_20260415");
    assert.equal(d1.normStem, "系统架构蓝图");
    assert.equal(d1.tokens.dateStamp, 20260401);
    assert.equal(d2.normStem, "系统架构蓝图");
    assert.equal(d2.tokens.dateStamp, 20260415);
  });

  it("enforces ALL mandatory anti-false-merge invariants (Q1/Q2, 2025/2026, Part1/Part2, ordinals, protocols, periodic/invoices)", () => {
    const assertDistinctStems = (left: string, right: string, label: string) => {
      const a = normalizeStemAndExtractTokens(left);
      const b = normalizeStemAndExtractTokens(right);
      assert.notEqual(a.normStem, b.normStem, `[${label}] "${left}" and "${right}" MUST NOT normalize to same stem "${a.normStem}"`);
    };

    // Quarters & halves
    assertDistinctStems("2026_Q1_汇报", "2026_Q2_汇报", "quarters");
    assertDistinctStems("2026上半年汇报", "2026下半年汇报", "halves");
    assertDistinctStems("第一季度复盘", "第二季度复盘", "cjk quarters");

    // Years & year-months
    assertDistinctStems("2025年度报告", "2026年度报告", "years");
    assertDistinctStems("2026-01_运营报告", "2026-02_运营报告", "year-months");

    // Parts, chapters, phases, waves, appendices
    assertDistinctStems("架构_Part1", "架构_Part2", "parts");
    assertDistinctStems("交付_Phase1", "交付_Phase2", "phases");
    assertDistinctStems("Wave1_设计", "Wave2_设计", "waves");
    assertDistinctStems("手册_第一章", "手册_第二章", "cjk chapters");
    assertDistinctStems("附件1_清单", "附件2_清单", "appendices");

    // Leading ordinals
    assertDistinctStems("01-intro", "02-intro", "leading ordinals");

    // Protocol tokens & qualifiers
    assertDistinctStems("ipv4_routing", "ipv6_routing", "ipv4 vs ipv6");
    assertDistinctStems("spec_CN", "spec_EN", "language qualifiers");
    assertDistinctStems("deploy_mac", "deploy_vps", "platform qualifiers");
    assert.equal(normalizeStemAndExtractTokens("sigv4_signer").normStem, "sigv4-signer");
    assert.equal(normalizeStemAndExtractTokens("s3v4_client").normStem, "s3v4-client");
    assert.equal(normalizeStemAndExtractTokens("http2_proxy").normStem, "http2-proxy");
    assert.equal(normalizeStemAndExtractTokens("oauth2_flow").normStem, "oauth2-flow");

    // Periodic & invoice docs NEVER strip daily dates
    assertDistinctStems("2026-01-10_发票", "2026-02-10_发票", "invoices");
    assertDistinctStems("2026-04-01_周报", "2026-04-08_周报", "weekly reports");
    assertDistinctStems("2026-04-01_meeting_notes", "2026-04-08_meeting_notes", "meeting minutes");
    assertDistinctStems("2026-01-10_invoice_acme", "2026-02-10_invoice_acme", "english invoices");
  });
});

describe("Wave 1-B: Scope, directory context, singleton & cross-format export guards", () => {
  it("isolates Downloads subdirs when entity_id === null, projectHub subdirs, cross-project/domain/sensitivity, and singleton kinds", () => {
    // 1. Downloads subdirs with entityId === null never merge
    const dlA = computeFamilyMeta(
      baseMetaInput({
        id: "art:downloads:vendorA/architecture.pdf",
        kind: "pdf",
        entityId: null,
        mountId: "downloads",
        uri: "/tmp/fictional/downloads/vendorA/architecture.pdf",
        title: "architecture",
      }),
    );
    const dlB = computeFamilyMeta(
      baseMetaInput({
        id: "art:downloads:vendorB/architecture.pdf",
        kind: "pdf",
        entityId: null,
        mountId: "downloads",
        uri: "/tmp/fictional/downloads/vendorB/architecture.pdf",
        title: "architecture",
      }),
    );
    const dlAOld = computeFamilyMeta(
      baseMetaInput({
        id: "art:downloads:vendorA/old/architecture.pdf",
        kind: "pdf",
        entityId: null,
        mountId: "downloads",
        uri: "/tmp/fictional/downloads/vendorA/old/architecture.pdf",
        title: "architecture",
      }),
    );
    assert.notEqual(dlA.docFamilyId, dlB.docFamilyId, "vendorA vs vendorB in Downloads MUST NOT merge");
    assert.equal(dlA.docFamilyId, dlAOld.docFamilyId, "trailing /old/ under same vendorA folds cleanly");

    // 2. ProjectHub distinct non-dated subdirs stay separate, while dated work-package folders fold
    const phCfg = {
      projectHubMounts: [
        {
          id: "projects",
          path: "/tmp/fictional/projects",
          domain: "work:main",
          org: "Acme",
          category: "office_doc",
        },
      ],
    } as unknown as KbConfig;
    const sub1 = computeFamilyMeta(
      baseMetaInput({
        id: "art:projects:2026-03-01-alpha/submod1/需求.docx",
        kind: "docx",
        category: "office_doc",
        mountId: "projects",
        uri: "/tmp/fictional/projects/2026-03-01-alpha/submod1/需求.docx",
        title: "需求",
      }),
      phCfg,
    );
    const sub2 = computeFamilyMeta(
      baseMetaInput({
        id: "art:projects:2026-03-01-alpha/submod2/需求.docx",
        kind: "docx",
        category: "office_doc",
        mountId: "projects",
        uri: "/tmp/fictional/projects/2026-03-01-alpha/submod2/需求.docx",
        title: "需求",
      }),
      phCfg,
    );
    assert.notEqual(sub1.docFamilyId, sub2.docFamilyId, "submod1/需求 vs submod2/需求 MUST NOT merge");

    const pkg1 = computeFamilyMeta(
      baseMetaInput({
        id: "art:projects:2026-03-01-alpha/方案_v1.docx",
        kind: "docx",
        category: "office_doc",
        mountId: "projects",
        uri: "/tmp/fictional/projects/2026-03-01-alpha/方案_v1.docx",
        title: "方案 v1",
      }),
      phCfg,
    );
    const pkg2 = computeFamilyMeta(
      baseMetaInput({
        id: "art:projects:2026-04-01-alpha/方案_v2.docx",
        kind: "docx",
        category: "office_doc",
        mountId: "projects",
        uri: "/tmp/fictional/projects/2026-04-01-alpha/方案_v2.docx",
        title: "方案 v2",
      }),
      phCfg,
    );
    assert.equal(pkg1.docFamilyId, pkg2.docFamilyId, "dated work packages of the same project fold into one family");

    // 3. Cross-project and cross-sensitivity never merge
    const projA = computeFamilyMeta(baseMetaInput({ entityId: "ent:proj:alpha", uri: "/tmp/docs/方案.md" }));
    const projB = computeFamilyMeta(baseMetaInput({ entityId: "ent:proj:beta", uri: "/tmp/docs/方案.md" }));
    const privA = computeFamilyMeta(
      baseMetaInput({ entityId: "ent:proj:alpha", sensitivity: "private_self", uri: "/tmp/docs/方案.md" }),
    );
    assert.notEqual(projA.docFamilyId, projB.docFamilyId);
    assert.notEqual(projA.docFamilyId, privA.docFamilyId);

    // 4. Singleton kinds always produce unique fam:single:*
    const s1 = computeFamilyMeta(baseMetaInput({ id: "art:sess:1", kind: "session_digest", uri: "/tmp/s1.jsonl" }));
    const s2 = computeFamilyMeta(baseMetaInput({ id: "art:sess:2", kind: "session_digest", uri: "/tmp/s1.jsonl" }));
    assert.ok(s1.docFamilyId.startsWith("fam:single:"));
    assert.notEqual(s1.docFamilyId, s2.docFamilyId);
    assert.equal(s1.exportKey, null);
  });

  it("keeps cross-format exports (.pptx and .pdf) in distinct canonical families and materializes same_source_export", () => {
    const db = openDb(":memory:");
    try {
      const pptxMeta = computeFamilyMeta(
        baseMetaInput({
          id: "art:docs:方案.pptx",
          kind: "pptx",
          category: "office_doc",
          uri: "/tmp/fictional/docs/方案.pptx",
          title: "方案",
        }),
      );
      const pdfMeta = computeFamilyMeta(
        baseMetaInput({
          id: "art:docs:方案.pdf",
          kind: "pdf",
          category: "office_doc",
          uri: "/tmp/fictional/docs/方案.pdf",
          title: "方案",
        }),
      );

      assert.equal(formatGroupForKind("pptx"), "deck");
      assert.equal(formatGroupForKind("pdf"), "pdf");
      assert.notEqual(pptxMeta.docFamilyId, pdfMeta.docFamilyId, ".pptx and .pdf MUST have separate doc_family_id");
      assert.ok(pptxMeta.exportKey && pptxMeta.exportKey === pdfMeta.exportKey, "must share exportKey");

      const ins = db.prepare(`
        INSERT INTO artifacts(
          id, kind, category, domain, entity_id, mount_id, uri, title, mtime, bytes, parsed_chars,
          sensitivity, doc_family_id, version_rank, version_label, lifecycle_status
        ) VALUES (?, ?, 'office_doc', 'work:main', 'ent:proj:alpha', 'docs', ?, '方案', ?, 1000, 1000, 'public_work', ?, ?, ?, 'canonical')
      `);
      ins.run(
        "art:docs:方案.pptx",
        "pptx",
        "/tmp/fictional/docs/方案.pptx",
        1000,
        pptxMeta.docFamilyId,
        pptxMeta.versionRankJson,
        pptxMeta.versionLabel,
      );
      ins.run(
        "art:docs:方案.pdf",
        "pdf",
        "/tmp/fictional/docs/方案.pdf",
        2000,
        pdfMeta.docFamilyId,
        pdfMeta.versionRankJson,
        pdfMeta.versionLabel,
      );

      recomputeAllFamilies(db);
      rebuildAllDocRelations(db);

      const statuses = (
        db
          .prepare("SELECT id, lifecycle_status FROM artifacts ORDER BY id")
          .all() as unknown as { id: string; lifecycle_status: string }[]
      ).map((r) => ({ ...r }));
      assert.deepEqual(statuses, [
        { id: "art:docs:方案.pdf", lifecycle_status: "canonical" },
        { id: "art:docs:方案.pptx", lifecycle_status: "canonical" },
      ]);

      const exportEdges = (
        db
          .prepare("SELECT src_id, dst_id, rel_type FROM doc_relations WHERE rel_type = 'same_source_export' ORDER BY src_id")
          .all() as unknown as { src_id: string; dst_id: string; rel_type: string }[]
      ).map((r) => ({ ...r }));
      assert.deepEqual(exportEdges, [
        { src_id: "art:docs:方案.pdf", dst_id: "art:docs:方案.pptx", rel_type: "same_source_export" },
        { src_id: "art:docs:方案.pptx", dst_id: "art:docs:方案.pdf", rel_type: "same_source_export" },
      ]);
    } finally {
      db.close();
    }
  });
});
