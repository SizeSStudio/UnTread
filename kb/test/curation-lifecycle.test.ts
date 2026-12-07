// Wave 1-B tests: 4-state lifecycle detection, provably transitive permutation-invariant 2-stage canonical election,
// applyDocMetaOverride transitions, privacy escalation (work/* & sessions/* -> personal/*), and delete re-election.
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, unlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, describe, it } from "node:test";
import { openDb } from "../src/db.ts";
import { runIngest } from "../src/ingest.ts";
import { computeFamilyMeta, normalizeStemAndExtractTokens } from "../src/curation/family.ts";
import {
  detectLifecycleBase,
  electFamilyCanonical,
  LIVING_TRUNK_GRACE_MS,
  recomputeFamily,
  type FamilyElectionCandidate,
} from "../src/curation/lifecycle.ts";
import { applyDocMetaOverride, DocMetaError } from "../src/curation/override.ts";
import type { KbConfig } from "../src/types.ts";

const tempRoots: string[] = [];
function makeTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempRoots.push(dir);
  return dir;
}

after(() => {
  for (const dir of tempRoots) {
    try {
      rmSync(dir, { recursive: true, force: true });
    } catch {
      // ignore cleanup errors
    }
  }
});

function makeCandidate(
  id: string,
  stem: string,
  mtime: number,
  extra?: { uri?: string; category?: string; domain?: string; override?: { override_lifecycle?: string; pin_canonical?: number } },
): FamilyElectionCandidate {
  const { tokens } = normalizeStemAndExtractTokens(stem);
  const base = detectLifecycleBase({
    kind: "markdown",
    category: extra?.category ?? "wiki_note",
    domain: extra?.domain ?? "work:main",
    uri: extra?.uri ?? `/tmp/fictional/docs/${stem}.md`,
    tokens,
    override: extra?.override ?? null,
  });
  return { id, mtime, tokens, base };
}

function permutations<T>(arr: readonly T[]): T[][] {
  if (arr.length <= 1) return [[...arr]];
  const out: T[][] = [];
  for (let i = 0; i < arr.length; i++) {
    const rest = [...arr.slice(0, i), ...arr.slice(i + 1)];
    for (const p of permutations(rest)) out.push([arr[i]!, ...p]);
  }
  return out;
}

describe("Wave 1-B: Provably transitive 2-stage canonical election", () => {
  it("v2 beats stale v1_final, v2_final beats v2, v21 beats v2, v1.10 beats v1.2, non-copy beats copy", () => {
    const t = 1_700_000_000_000;

    // v2 beats stale v1_final (even if v1_final has newer mtime!)
    const r1 = electFamilyCanonical([
      makeCandidate("a:v1f", "方案v1_final", t + 500_000),
      makeCandidate("a:v2", "方案v2", t),
    ]);
    assert.equal(r1.winnerId, "a:v2");

    // v2_final beats v2
    const r2 = electFamilyCanonical([
      makeCandidate("a:v2", "方案v2", t + 500_000),
      makeCandidate("a:v2f", "方案_v2_final", t),
    ]);
    assert.equal(r2.winnerId, "a:v2f");

    // Numeric semver comparison (v21 > v2, v1.10 > v1.2)
    const r3 = electFamilyCanonical([
      makeCandidate("a:v2", "方案_v2", t),
      makeCandidate("a:v21", "方案_v21", t),
    ]);
    assert.equal(r3.winnerId, "a:v21");

    const r4 = electFamilyCanonical([
      makeCandidate("a:v1.2", "方案_v1.2", t),
      makeCandidate("a:v1.10", "方案_v1.10", t),
    ]);
    assert.equal(r4.winnerId, "a:v1.10");

    // Non-copy beats copy
    const r5 = electFamilyCanonical([
      makeCandidate("a:copy", "方案_v2 (1)", t + 500_000),
      makeCandidate("a:orig", "方案_v2", t),
    ]);
    assert.equal(r5.winnerId, "a:orig");
  });

  it("applies 60s living-trunk grace rule for unversioned vs versioned and is 100% permutation-invariant (zero Condorcet cycles)", () => {
    const baseTime = 1_700_000_000_000;

    // Living trunk DESIGN.md edited > 60s after DESIGN.v0.25.md wins
    const trunkWins = electFamilyCanonical([
      makeCandidate("a:v025", "DESIGN.v0.25", baseTime),
      makeCandidate("a:trunk", "DESIGN", baseTime + LIVING_TRUNK_GRACE_MS + 1),
    ]);
    assert.equal(trunkWins.winnerId, "a:trunk");

    // Unversioned copy NEVER wins as living trunk
    const copyLoses = electFamilyCanonical([
      makeCandidate("a:v025", "DESIGN.v0.25", baseTime),
      makeCandidate("a:trunk-copy", "DESIGN (1)", baseTime + LIVING_TRUNK_GRACE_MS + 99_999),
    ]);
    assert.equal(copyLoses.winnerId, "a:v025");

    // Unversioned within 60s of versioned yields to versioned
    const versionWins = electFamilyCanonical([
      makeCandidate("a:v025", "DESIGN.v0.25", baseTime),
      makeCandidate("a:trunk", "DESIGN", baseTime + LIVING_TRUNK_GRACE_MS),
    ]);
    assert.equal(versionWins.winnerId, "a:v025");

    // Exhaustive 5! = 120 permutation invariance proof across mixed versioned, unversioned, copy, draft, and legacy
    const mix: FamilyElectionCandidate[] = [
      makeCandidate("c:v1_final", "方案v1_final", baseTime + 20_000),
      makeCandidate("c:v2", "方案v2", baseTime + 10_000),
      makeCandidate("c:trunk", "方案", baseTime + 90_000), // > v2.mtime + 60_000 -> wins!
      makeCandidate("c:draft", "方案_draft", baseTime + 999_000),
      makeCandidate("c:legacy", "方案_v99", baseTime + 999_000, { uri: "/tmp/fictional/archive/方案_v99.md" }),
    ];

    const perms = permutations(mix);
    assert.equal(perms.length, 120);
    for (const perm of perms) {
      const res = electFamilyCanonical(perm);
      assert.equal(res.winnerId, "c:trunk", "winner must be identical across all 120 permutations");
      const byId = new Map(res.outcomes.map((o) => [o.id, o]));
      assert.equal(byId.get("c:trunk")?.lifecycleStatus, "canonical");
      assert.equal(byId.get("c:v2")?.lifecycleStatus, "superseded");
      assert.equal(byId.get("c:v2")?.supersededBy, "c:trunk");
      assert.equal(byId.get("c:v1_final")?.lifecycleStatus, "superseded");
      assert.equal(byId.get("c:v1_final")?.supersededBy, "c:trunk");
      assert.equal(byId.get("c:draft")?.lifecycleStatus, "draft");
      assert.equal(byId.get("c:legacy")?.lifecycleStatus, "legacy");
    }
  });
});

describe("Wave 1-B: applyDocMetaOverride state transitions & privacy escalation re-archival", () => {
  it("handles pin/unpin, demote auto-promotion, conflicting_meta/unknown_entity/not_found errors, and entity_id:null inbox rules", () => {
    const db = openDb(":memory:");
    try {
      db.prepare(
        "INSERT INTO entities(id, kind, domain, name) VALUES ('ent:proj:alpha', 'project', 'work:main', 'Alpha'), ('ent:proj:beta', 'project', 'work:main', 'Beta')",
      ).run();

      const m1 = computeFamilyMeta({
        id: "art:docs:plan_v1.md",
        kind: "markdown",
        category: "wiki_note",
        domain: "work:main",
        entityId: "ent:proj:alpha",
        mountId: "docs",
        sensitivity: "public_work",
        uri: "/tmp/fictional/docs/plan_v1.md",
        title: "Plan v1",
      });
      const m2 = computeFamilyMeta({
        id: "art:docs:plan_v2.md",
        kind: "markdown",
        category: "wiki_note",
        domain: "work:main",
        entityId: "ent:proj:alpha",
        mountId: "docs",
        sensitivity: "public_work",
        uri: "/tmp/fictional/docs/plan_v2.md",
        title: "Plan v2",
      });
      assert.equal(m1.docFamilyId, m2.docFamilyId);

      const ins = db.prepare(`
        INSERT INTO artifacts(
          id, kind, category, domain, entity_id, mount_id, uri, title, mtime, bytes, parsed_chars,
          sensitivity, doc_family_id, version_rank, version_label
        ) VALUES (?, 'markdown', 'wiki_note', 'work:main', 'ent:proj:alpha', 'docs', ?, ?, ?, 100, 100, 'public_work', ?, ?, ?)
      `);
      ins.run("art:docs:plan_v1.md", "/tmp/fictional/docs/plan_v1.md", "Plan v1", 1000, m1.docFamilyId, m1.versionRankJson, m1.versionLabel);
      ins.run("art:docs:plan_v2.md", "/tmp/fictional/docs/plan_v2.md", "Plan v2", 2000, m2.docFamilyId, m2.versionRankJson, m2.versionLabel);
      recomputeFamily(db, m1.docFamilyId);

      // Error contracts
      assert.throws(
        () => applyDocMetaOverride(db, { artifact_id: "art:missing" }),
        (err: unknown) => err instanceof DocMetaError && err.code === "not_found" && err.status === 404,
      );
      assert.throws(
        () => applyDocMetaOverride(db, { artifact_id: "art:docs:plan_v1.md", pin_canonical: true, lifecycle_status: "legacy" }),
        (err: unknown) => err instanceof DocMetaError && err.code === "conflicting_meta" && err.status === 409,
      );
      assert.throws(
        () => applyDocMetaOverride(db, { artifact_id: "art:docs:plan_v1.md", entity_id: "ent:nonexistent" }),
        (err: unknown) => err instanceof DocMetaError && err.code === "unknown_entity" && err.status === 409,
      );

      // 1. pin_canonical: true on v1 promotes v1 and demotes v2 -> superseded, returning v2 in affected_docs
      const pinned = applyDocMetaOverride(db, { artifact_id: "art:docs:plan_v1.md", pin_canonical: true, note: "hold v1" });
      assert.equal(pinned.doc.lifecycle_status, "canonical");
      assert.equal(pinned.doc.pin_canonical, true);
      assert.equal(pinned.doc.lifecycle_source, "human");
      assert.equal(pinned.affected_docs.length, 1);
      assert.equal(pinned.affected_docs[0]!.id, "art:docs:plan_v2.md");
      assert.equal(pinned.affected_docs[0]!.lifecycle_status, "superseded");
      assert.equal(pinned.affected_docs[0]!.superseded_by, "art:docs:plan_v1.md");
      assert.equal(pinned.wiki_queued, true);

      // 2. pin_canonical: false clears pin and re-runs 2-stage auto election (v2 returns to canonical!)
      const unpinned = applyDocMetaOverride(db, { artifact_id: "art:docs:plan_v1.md", pin_canonical: false });
      assert.equal(unpinned.doc.lifecycle_status, "superseded");
      assert.equal(unpinned.doc.pin_canonical, false);
      assert.equal(unpinned.doc.superseded_by, "art:docs:plan_v2.md");
      assert.ok(unpinned.affected_docs.some((d) => d.id === "art:docs:plan_v2.md" && d.lifecycle_status === "canonical"));

      // 3. Demoting current canonical (v2) to legacy auto-promotes v1 to canonical!
      const demoted = applyDocMetaOverride(db, { artifact_id: "art:docs:plan_v2.md", lifecycle_status: "legacy" });
      assert.equal(demoted.doc.lifecycle_status, "legacy");
      assert.equal(demoted.doc.lifecycle_source, "human");
      assert.ok(demoted.affected_docs.some((d) => d.id === "art:docs:plan_v1.md" && d.lifecycle_status === "canonical"));

      // 4. entity_id: null -> inbox_state = 'pending' for canonical, 'resolved' for legacy
      const clearedCanon = applyDocMetaOverride(db, { artifact_id: "art:docs:plan_v1.md", entity_id: null });
      assert.equal(clearedCanon.doc.entity_id, null);
      assert.equal(clearedCanon.doc.classification_source, "l1_human");
      assert.equal(clearedCanon.doc.inbox_state, "pending");

      const clearedLegacy = applyDocMetaOverride(db, {
        artifact_id: "art:docs:plan_v2.md",
        entity_id: null,
        lifecycle_status: "legacy",
      });
      assert.equal(clearedLegacy.doc.entity_id, null);
      assert.equal(clearedLegacy.doc.inbox_state, "resolved");
    } finally {
      db.close();
    }
  });

  it("enforces privacy escalation re-archival when moving work/* or sessions/* docs into private_self (local vs remote/online)", () => {
    const dir = makeTempDir("kb-priv-esc-");
    const localDoc = join(dir, "work-plan.md");
    const localSess = join(dir, "session.jsonl");
    writeFileSync(localDoc, "# Work Plan\nSensitive content.\n", "utf8");
    writeFileSync(localSess, '{"type":"user","text":"hello"}\n', "utf8");

    const db = openDb(":memory:");
    try {
      db.prepare(
        "INSERT INTO entities(id, kind, domain, name) VALUES ('ent:proj:priv', 'project', 'study:personal', 'Private Space')",
      ).run();

      const shaDoc = "a".repeat(64);
      const shaSess = "b".repeat(64);
      const shaOnline = "c".repeat(64);

      const ins = db.prepare(`
        INSERT INTO artifacts(
          id, kind, category, domain, entity_id, mount_id, uri, title, mtime, bytes, parsed_chars,
          sensitivity, blob_key, blob_sha256, blob_encoding, blob_bytes, original_bytes, vault_status
        ) VALUES (?, ?, 'wiki_note', 'work:main', NULL, 'm', ?, ?, 1000, 100, 100, 'public_work', ?, ?, ?, 100, 100, 'stored')
      `);
      ins.run("art:local:doc", "markdown", localDoc, "Local Doc", `work/aa/${shaDoc}`, shaDoc, "identity");
      ins.run("art:local:sess", "session_digest", localSess, "Local Session", `sessions/bb/${shaSess}.jsonl.gz`, shaSess, "gzip");
      ins.run("art:online:doc", "feishu_doc", "feishu://doc/abc", "Online Doc", `work/cc/${shaOnline}`, shaOnline, "identity");

      // 1. Local work/* file -> remapped to personal/*, vault_status='pending', enqueued in vault_upload_queue
      applyDocMetaOverride(db, { artifact_id: "art:local:doc", entity_id: "ent:proj:priv" });
      const docRow = db
        .prepare("SELECT sensitivity, blob_key, vault_status FROM artifacts WHERE id = 'art:local:doc'")
        .get() as { sensitivity: string; blob_key: string; vault_status: string };
      assert.equal(docRow.sensitivity, "private_self");
      assert.equal(docRow.blob_key, `personal/aa/${shaDoc}`);
      assert.equal(docRow.vault_status, "pending");
      const qDoc = db
        .prepare("SELECT artifact_id, source_path, encoding, sensitivity, is_spool FROM vault_upload_queue WHERE blob_key = ?")
        .get(`personal/aa/${shaDoc}`) as { artifact_id: string; source_path: string; encoding: string; sensitivity: string; is_spool: number };
      assert.equal(qDoc.artifact_id, "art:local:doc");
      assert.equal(qDoc.source_path, localDoc);
      assert.equal(qDoc.encoding, "identity");
      assert.equal(qDoc.sensitivity, "private_self");
      assert.equal(qDoc.is_spool, 0);

      // 2. Local sessions/* file -> remapped to personal/* with encoding='gzip' per Spec §3.1 B, enqueued
      applyDocMetaOverride(db, { artifact_id: "art:local:sess", entity_id: "ent:proj:priv" });
      const sessRow = db
        .prepare("SELECT sensitivity, blob_key, blob_encoding, vault_status FROM artifacts WHERE id = 'art:local:sess'")
        .get() as { sensitivity: string; blob_key: string; blob_encoding: string; vault_status: string };
      assert.equal(sessRow.sensitivity, "private_self");
      assert.equal(sessRow.blob_key, `personal/bb/${shaSess}`);
      assert.equal(sessRow.blob_encoding, "gzip");
      assert.equal(sessRow.vault_status, "pending");
      const qSess = db
        .prepare("SELECT encoding, sensitivity FROM vault_upload_queue WHERE blob_key = ?")
        .get(`personal/bb/${shaSess}`) as { encoding: string; sensitivity: string };
      assert.equal(qSess.encoding, "gzip");
      assert.equal(qSess.sensitivity, "private_self");

      // 3. Online snapshot (non-local URI) -> clears plaintext work/* blob_key = '', vault_status = 'pending'
      applyDocMetaOverride(db, { artifact_id: "art:online:doc", entity_id: "ent:proj:priv" });
      const onlineRow = db
        .prepare("SELECT sensitivity, blob_key, vault_status FROM artifacts WHERE id = 'art:online:doc'")
        .get() as { sensitivity: string; blob_key: string; vault_status: string };
      assert.equal(onlineRow.sensitivity, "private_self");
      assert.equal(onlineRow.blob_key, "");
      assert.equal(onlineRow.vault_status, "pending");
    } finally {
      db.close();
    }
  });

  it("end-to-end runIngest re-elects v1 as canonical when v2 is deleted and touches dirty_entities", async () => {
    const root = makeTempDir("kb-life-ingest-");
    const docsDir = join(root, "docs");
    const dataDir = join(root, "data");
    mkdirSync(docsDir, { recursive: true });
    mkdirSync(dataDir, { recursive: true });

    writeFileSync(join(docsDir, "方案v1_final.md"), "# 方案 v1\nCONTENT_V1_OLD\n", "utf8");
    writeFileSync(join(docsDir, "方案v2.md"), "# 方案 v2\nCONTENT_V2_NEW\n", "utf8");
    writeFileSync(join(docsDir, "keep-1.md"), "# Keep 1\nKEEP_1\n", "utf8");
    writeFileSync(join(docsDir, "keep-2.md"), "# Keep 2\nKEEP_2\n", "utf8");

    const cfg: KbConfig = {
      dbPath: join(dataDir, "kb.sqlite"),
      snapshotHtmlPath: join(dataDir, "snap.html"),
      mcpLogPath: join(dataDir, "mcp.jsonl"),
      sessionLookbackDays: 30,
      maxFileBytes: 5_000_000,
      excludePatterns: [],
      seedEntities: [{ id: "ent:proj:alpha", kind: "project", domain: "work:main", name: "Alpha", summary: "Alpha" }],
      routingRules: { defaultWorkDomain: "work:main" },
      repoRoots: [],
      wikiMounts: [{ id: "docs", path: docsDir, defaultDomain: "work:main", defaultEntityId: "ent:proj:alpha", category: "wiki_note" }],
      agentLogSources: [],
      onlineSources: [],
    };
    const db = openDb(cfg.dbPath);
    try {
      await runIngest(db, cfg, root, { skipOnline: true });
      const r1 = (
        db
          .prepare("SELECT id, lifecycle_status, superseded_by FROM artifacts WHERE id LIKE '%方案%' ORDER BY id")
          .all() as unknown as { id: string; lifecycle_status: string; superseded_by: string | null }[]
      ).map((r) => ({ ...r }));
      assert.deepEqual(r1, [
        { id: "art:docs:方案v1_final.md", lifecycle_status: "superseded", superseded_by: "art:docs:方案v2.md" },
        { id: "art:docs:方案v2.md", lifecycle_status: "canonical", superseded_by: null },
      ]);

      // Delete v2 (1/4 = 25% <= 30% breaker) -> v1 automatically becomes canonical!
      unlinkSync(join(docsDir, "方案v2.md"));
      await runIngest(db, cfg, root, { skipOnline: true });
      const v1After = db
        .prepare("SELECT lifecycle_status, superseded_by FROM artifacts WHERE id = 'art:docs:方案v1_final.md'")
        .get() as { lifecycle_status: string; superseded_by: string | null };
      assert.equal(v1After.lifecycle_status, "canonical");
      assert.equal(v1After.superseded_by, null);

      const dirty = db
        .prepare("SELECT entity_id, change_count FROM dirty_entities WHERE entity_id = 'ent:proj:alpha'")
        .get() as { entity_id: string; change_count: number } | undefined;
      assert.ok(dirty && dirty.change_count >= 2);
    } finally {
      db.close();
    }
  });

  it("enforces single-canonical invariance across duplicate human canonical overrides and sequential lifecycle_status updates", () => {
    // 1. Direct electFamilyCanonical with two human canonical locks MUST elect exactly one canonical winner
    const dupElection = electFamilyCanonical([
      makeCandidate("a", "方案v1.md", 1000, { override: { override_lifecycle: "canonical", pin_canonical: 0 } }),
      makeCandidate("b", "方案v2.md", 2000, { override: { override_lifecycle: "canonical", pin_canonical: 0 } }),
    ]);
    assert.equal(dupElection.winnerId, "b");
    const canonOutcomes = dupElection.outcomes.filter((o) => o.lifecycleStatus === "canonical");
    assert.equal(canonOutcomes.length, 1);
    assert.equal(canonOutcomes[0]!.id, "b");
    const demotedA = dupElection.outcomes.find((o) => o.id === "a")!;
    assert.equal(demotedA.lifecycleStatus, "superseded");
    assert.equal(demotedA.supersededBy, "b");

    // 2. Sequential applyDocMetaOverride(..., { lifecycle_status: "canonical" }) without pin_canonical
    const db = openDb(":memory:");
    try {
      db.prepare("INSERT INTO entities(id, kind, domain, name) VALUES ('ent:proj:alpha', 'project', 'work:main', 'Alpha')").run();
      const f1 = computeFamilyMeta({
        id: "art:v1",
        kind: "markdown",
        category: "wiki_note",
        domain: "work:main",
        entityId: "ent:proj:alpha",
        mountId: "m",
        sensitivity: "public_work",
        uri: "/fictional/docs/plan_v1.md",
        title: "plan_v1.md",
      });
      const f2 = computeFamilyMeta({
        id: "art:v2",
        kind: "markdown",
        category: "wiki_note",
        domain: "work:main",
        entityId: "ent:proj:alpha",
        mountId: "m",
        sensitivity: "public_work",
        uri: "/fictional/docs/plan_v2.md",
        title: "plan_v2.md",
      });
      assert.equal(f1.docFamilyId, f2.docFamilyId);
      const ins = db.prepare(`
        INSERT INTO artifacts(
          id, kind, category, domain, entity_id, mount_id, uri, title, mtime, bytes, parsed_chars,
          sensitivity, doc_family_id, lifecycle_status, lifecycle_source
        ) VALUES (?, 'markdown', 'wiki_note', 'work:main', 'ent:proj:alpha', 'm', ?, ?, ?, 100, 100, 'public_work', ?, 'canonical', 'auto')
      `);
      ins.run("art:v1", "/fictional/docs/plan_v1.md", "plan_v1.md", 1000, f1.docFamilyId);
      ins.run("art:v2", "/fictional/docs/plan_v2.md", "plan_v2.md", 2000, f2.docFamilyId);

      // Promote v1 first (older mtime), then promote v2, then promote v1 again
      applyDocMetaOverride(db, { artifact_id: "art:v1", lifecycle_status: "canonical" });
      let rows = db
        .prepare("SELECT id, lifecycle_status, superseded_by FROM artifacts ORDER BY id")
        .all() as unknown as { id: string; lifecycle_status: string; superseded_by: string | null }[];
      assert.equal(rows.filter((r) => r.lifecycle_status === "canonical").length, 1);
      assert.equal(rows.find((r) => r.id === "art:v1")!.lifecycle_status, "canonical");
      assert.equal(rows.find((r) => r.id === "art:v2")!.lifecycle_status, "superseded");

      applyDocMetaOverride(db, { artifact_id: "art:v2", lifecycle_status: "canonical" });
      rows = db
        .prepare("SELECT id, lifecycle_status, superseded_by FROM artifacts ORDER BY id")
        .all() as unknown as { id: string; lifecycle_status: string; superseded_by: string | null }[];
      assert.equal(rows.filter((r) => r.lifecycle_status === "canonical").length, 1);
      assert.equal(rows.find((r) => r.id === "art:v2")!.lifecycle_status, "canonical");
      assert.equal(rows.find((r) => r.id === "art:v1")!.lifecycle_status, "superseded");
      assert.equal(rows.find((r) => r.id === "art:v1")!.superseded_by, "art:v2");

      // Promoting older v1 back MUST clear v2's non-pinned canonical lock and demote v2
      applyDocMetaOverride(db, { artifact_id: "art:v1", lifecycle_status: "canonical" });
      rows = db
        .prepare("SELECT id, lifecycle_status, superseded_by FROM artifacts ORDER BY id")
        .all() as unknown as { id: string; lifecycle_status: string; superseded_by: string | null }[];
      assert.equal(rows.filter((r) => r.lifecycle_status === "canonical").length, 1);
      assert.equal(rows.find((r) => r.id === "art:v1")!.lifecycle_status, "canonical");
      assert.equal(rows.find((r) => r.id === "art:v2")!.lifecycle_status, "superseded");
      assert.equal(rows.find((r) => r.id === "art:v2")!.superseded_by, "art:v1");
    } finally {
      db.close();
    }
  });

  it("removes stale graph_edges(has_artifact) and doc_relations(links_repo) on entity reassignment and unassignment", () => {
    const db = openDb(":memory:");
    try {
      db.prepare(`
        INSERT INTO entities(id, kind, domain, name) VALUES
          ('ent:repo:old', 'repo', 'work:main', 'Old Repo'),
          ('ent:repo:new', 'repo', 'work:main', 'New Repo')
      `).run();
      db.prepare(`
        INSERT INTO artifacts(
          id, kind, category, domain, entity_id, mount_id, uri, title, mtime, bytes, parsed_chars, sensitivity
        ) VALUES ('art:code:1', 'markdown', 'repo_doc', 'work:main', 'ent:repo:old', 'm', '/fictional/old/README.md', 'README', 1000, 100, 100, 'public_work')
      `).run();
      db.prepare(
        "INSERT INTO graph_edges(src, dst, rel, weight) VALUES ('ent:repo:old', 'art:code:1', 'has_artifact', 1.0)",
      ).run();
      db.prepare(
        "INSERT INTO doc_relations(src_id, dst_id, rel_type, weight, meta_json, updated_at) VALUES ('art:code:1', 'ent:repo:old', 'links_repo', 1.0, '{}', '2026-01-01T00:00:00Z')",
      ).run();

      // Reassign from ent:repo:old -> ent:repo:new
      applyDocMetaOverride(db, { artifact_id: "art:code:1", entity_id: "ent:repo:new" });
      const geAfterMove = (
        db.prepare("SELECT src, dst, rel FROM graph_edges WHERE dst = 'art:code:1' AND rel = 'has_artifact'").all() as unknown as {
          src: string;
          dst: string;
          rel: string;
        }[]
      ).map((r) => ({ ...r }));
      assert.deepEqual(geAfterMove, [{ src: "ent:repo:new", dst: "art:code:1", rel: "has_artifact" }]);

      const drAfterMove = (
        db.prepare("SELECT src_id, dst_id, rel_type FROM doc_relations WHERE src_id = 'art:code:1' AND rel_type = 'links_repo'").all() as unknown as {
          src_id: string;
          dst_id: string;
          rel_type: string;
        }[]
      ).map((r) => ({ ...r }));
      assert.deepEqual(drAfterMove, [{ src_id: "art:code:1", dst_id: "ent:repo:new", rel_type: "links_repo" }]);

      // Unassign -> removes both has_artifact and links_repo cleanly
      applyDocMetaOverride(db, { artifact_id: "art:code:1", entity_id: null });
      assert.equal(
        db.prepare("SELECT COUNT(*) AS n FROM graph_edges WHERE dst = 'art:code:1' AND rel = 'has_artifact'").get()?.n,
        0,
      );
      assert.equal(
        db.prepare("SELECT COUNT(*) AS n FROM doc_relations WHERE src_id = 'art:code:1' AND rel_type = 'links_repo'").get()?.n,
        0,
      );
    } finally {
      db.close();
    }
  });
});
