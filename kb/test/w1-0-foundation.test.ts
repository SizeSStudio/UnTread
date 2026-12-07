// Wave 1-0 foundation tests:
// 1. Fresh & legacy idempotent schema DDL (all Wave 1 columns, tables, indexes, ingest_lease preserved).
// 2. isCatchAllOrNull + INSERT ... ON CONFLICT(id) DO UPDATE (sensitivity, Vault, L3 weak-incoming guard R2-P1-2,
//    origin_node, privacy escalation work/* -> personal/* re-archival).
// 3. artifact_versions revert-safe upsert (shaA -> shaB -> shaA) & 20-row unpinned retention prune (pinned preserved).
// 4. pruneVanished scoped strictly by origin_node (both delete filter and 30% breaker denominator).
// 5. Vault types/read stub contracts & import-check HUB_KB_READONLY boundary.
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, unlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { after, describe, it } from "node:test";
import { isCatchAllOrNull } from "../src/curation/ingest-hook.ts";
import { applyL3Results } from "../src/curation/llm-classify.ts";
import { applyDocMetaOverride, DocMetaError } from "../src/curation/override.ts";
import { initSchema, openDb } from "../src/db.ts";
import { runIngest } from "../src/ingest.ts";
import { createIngestContext } from "../src/ingest/context.ts";
import { pruneVanished } from "../src/ingest/finalize.ts";
import { enqueueFile, recordArtifactVersion, upsertArtifactFull } from "../src/ingest/writer.ts";
import {
  getEntityEvidenceBundle,
  getKbDocDetail,
  getL3Candidates,
  queryKbDocs,
  resolveArtifactBlob,
} from "../src/query.ts";
import { DOC_CLASSES, KB_TOOLS, LIFECYCLE_STATUSES, type KbConfig } from "../src/types.ts";
import { createReadOnlyBlobStore } from "../src/vault/read.ts";
import {
  expectedUtev1Size,
  UTEV1_CHUNK_SIZE,
  VAULT_KEY_RE,
  VaultDecryptRequiredError,
} from "../src/vault/types.ts";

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

function makeMinimalConfig(root: string, overrides: Partial<KbConfig> = {}): KbConfig {
  const dataDir = join(root, "data");
  mkdirSync(dataDir, { recursive: true });
  return {
    dbPath: join(dataDir, "kb.sqlite"),
    snapshotHtmlPath: join(dataDir, "snapshot.html"),
    mcpLogPath: join(dataDir, "mcp.jsonl"),
    wikiViewDir: join(dataDir, "wiki-view"),
    sessionLookbackDays: 30,
    maxFileBytes: 5_000_000,
    excludePatterns: [],
    routingRules: {
      defaultWorkDomain: "work:main",
      defaultWorkEntityId: "ent:org:default-work",
      catchAllEntityIds: ["ent:org:catchall"],
      feishuSpaceBindings: { spc_demo: "ent:proj:alpha" },
    },
    repoRoots: [],
    wikiMounts: [],
    agentLogSources: [],
    onlineSources: [],
    ...overrides,
  };
}

describe("Wave 1-0.1: Schema DDL & idempotent legacy migration", () => {
  it("creates all Wave 1 columns, tables, and indexes on a fresh DB while preserving ingest_lease", () => {
    const db = openDb(":memory:");
    try {
      const artCols = new Set(
        (db.prepare("PRAGMA table_info(artifacts)").all() as unknown as { name: string }[]).map((c) => c.name),
      );
      for (const col of [
        "doc_class",
        "doc_class_confidence",
        "entity_confidence",
        "classification_source",
        "classification_reason",
        "inbox_state",
        "doc_family_id",
        "version_rank",
        "version_label",
        "lifecycle_status",
        "lifecycle_source",
        "superseded_by",
        "blob_key",
        "blob_sha256",
        "blob_encoding",
        "blob_bytes",
        "original_bytes",
        "blob_mime",
        "vault_status",
        "origin_node",
      ]) {
        assert.ok(artCols.has(col), `artifacts missing column: ${col}`);
      }

      const ovCols = new Set(
        (db.prepare("PRAGMA table_info(human_overrides)").all() as unknown as { name: string }[]).map((c) => c.name),
      );
      for (const col of [
        "reassign_doc_class",
        "override_lifecycle",
        "pin_canonical",
        "rule_pattern",
        "rule_match_field",
      ]) {
        assert.ok(ovCols.has(col), `human_overrides missing column: ${col}`);
      }

      const tables = new Set(
        (
          db.prepare("SELECT name FROM sqlite_master WHERE type = 'table'").all() as unknown as { name: string }[]
        ).map((t) => t.name),
      );
      for (const tbl of [
        "ingest_lease",
        "artifact_versions",
        "doc_relations",
        "doc_classification_cache",
        "dirty_entities",
        "vault_upload_queue",
        "kb_delta_log",
      ]) {
        assert.ok(tables.has(tbl), `missing table: ${tbl}`);
      }

      const indexes = new Set(
        (
          db.prepare("SELECT name FROM sqlite_master WHERE type = 'index'").all() as unknown as { name: string }[]
        ).map((i) => i.name),
      );
      for (const idx of [
        "idx_artifacts_lifecycle",
        "idx_artifacts_family",
        "idx_artifacts_class",
        "idx_artifacts_inbox",
        "idx_artifacts_entity_life",
        "idx_artifacts_blob_sha",
        "idx_artifacts_origin",
        "idx_artver_art",
        "idx_artver_sha",
        "idx_docrel_dst",
        "idx_docrel_src_type",
        "idx_cls_cache_sha",
        "idx_dirty_domain",
        "idx_vault_q_retry",
      ]) {
        assert.ok(indexes.has(idx), `missing index: ${idx}`);
      }

      const leaseRow = db.prepare("SELECT id FROM ingest_lease WHERE id = 1").get() as { id: number } | undefined;
      assert.equal(leaseRow?.id, 1);
    } finally {
      db.close();
    }
  });

  it("migrates a legacy pre-Wave-1 DB idempotently without losing existing rows", () => {
    const db = new DatabaseSync(":memory:");
    try {
      // Simulate pre-Wave-1 schema (only original 19 artifacts cols and 8 human_overrides cols)
      db.exec(`
        CREATE TABLE meta(key TEXT PRIMARY KEY, val TEXT NOT NULL);
        CREATE TABLE entities(id TEXT PRIMARY KEY, kind TEXT NOT NULL, domain TEXT NOT NULL, name TEXT NOT NULL, summary TEXT NOT NULL DEFAULT '', aliases_json TEXT NOT NULL DEFAULT '[]', meta_json TEXT NOT NULL DEFAULT '{}');
        CREATE TABLE artifacts(
          id TEXT PRIMARY KEY, kind TEXT NOT NULL, category TEXT NOT NULL DEFAULT 'repo_doc',
          domain TEXT NOT NULL, entity_id TEXT, mount_id TEXT NOT NULL, uri TEXT NOT NULL,
          title TEXT NOT NULL, summary TEXT NOT NULL DEFAULT '', mtime INTEGER NOT NULL DEFAULT 0,
          bytes INTEGER NOT NULL DEFAULT 0, parsed_chars INTEGER NOT NULL DEFAULT 0,
          headings_json TEXT NOT NULL DEFAULT '[]', parse_status TEXT NOT NULL DEFAULT 'ok',
          parse_note TEXT NOT NULL DEFAULT '', content_sha256 TEXT NOT NULL DEFAULT '',
          duplicate_of TEXT, last_seen_run TEXT NOT NULL DEFAULT '', sensitivity TEXT NOT NULL DEFAULT 'standard'
        );
        CREATE TABLE human_overrides(
          target_key TEXT PRIMARY KEY, target_kind TEXT NOT NULL, verdict TEXT NOT NULL,
          reassign_entity TEXT, reassign_domain TEXT, claim_status TEXT,
          note TEXT NOT NULL DEFAULT '', updated_at TEXT NOT NULL
        );
      `);
      db.prepare(
        "INSERT INTO artifacts(id, kind, domain, mount_id, uri, title, sensitivity) VALUES ('art:legacy:1', 'markdown', 'work:main', 'm1', '/tmp/a.md', 'Legacy Doc', 'public_work')",
      ).run();
      db.prepare(
        "INSERT INTO human_overrides(target_key, target_kind, verdict, reassign_entity, updated_at) VALUES ('doc:art:legacy:1', 'artifact', 'reassigned', 'ent:alpha', '2026-01-01T00:00:00Z')",
      ).run();

      // Call initSchema twice to confirm idempotency
      initSchema(db);
      initSchema(db);

      const row = db
        .prepare(
          "SELECT doc_class, doc_class_confidence, entity_confidence, classification_source, inbox_state, lifecycle_status, lifecycle_source, blob_encoding, vault_status, origin_node FROM artifacts WHERE id = 'art:legacy:1'",
        )
        .get() as Record<string, unknown>;
      assert.equal(row.doc_class, "research_ref");
      assert.equal(row.doc_class_confidence, 1);
      assert.equal(row.entity_confidence, 1);
      assert.equal(row.classification_source, "l2_rule");
      assert.equal(row.inbox_state, "none");
      assert.equal(row.lifecycle_status, "canonical");
      assert.equal(row.lifecycle_source, "auto");
      assert.equal(row.blob_encoding, "identity");
      assert.equal(row.vault_status, "none");
      assert.equal(row.origin_node, "local");

      const ov = db
        .prepare("SELECT pin_canonical, reassign_doc_class, override_lifecycle, rule_pattern, rule_match_field FROM human_overrides WHERE target_key = 'doc:art:legacy:1'")
        .get() as Record<string, unknown>;
      assert.equal(ov.pin_canonical, 0);
      assert.equal(ov.reassign_doc_class, null);
      assert.equal(ov.override_lifecycle, null);
      assert.equal(ov.rule_pattern, null);
      assert.equal(ov.rule_match_field, null);
    } finally {
      db.close();
    }
  });
});

describe("Wave 1-0.2: isCatchAllOrNull & ON CONFLICT(id) DO UPDATE invariants", () => {
  it("isCatchAllOrNull distinguishes null/default/catch-all from concrete entities", () => {
    const root = makeTempDir("kb-w1-catchall-");
    const cfg = makeMinimalConfig(root);
    assert.equal(isCatchAllOrNull(null, cfg), true);
    assert.equal(isCatchAllOrNull(undefined, cfg), true);
    assert.equal(isCatchAllOrNull("", cfg), true);
    assert.equal(isCatchAllOrNull("ent:org:default-work", cfg), true);
    assert.equal(isCatchAllOrNull("ent:org:catchall", cfg), true);
    assert.equal(isCatchAllOrNull("ent:proj:alpha", cfg), false);
  });

  it("preserves sensitivity, Vault columns, L3 upgrades on weak incoming (both upsertArtifactFull & direct SQL), and origin_node", () => {
    const root = makeTempDir("kb-w1-upsert-");
    const cfg = makeMinimalConfig(root, { sync: { mode: "authority", nodeId: "vps" } });
    const db = openDb(":memory:");
    try {
      db.prepare(
        "INSERT INTO entities(id, kind, domain, name) VALUES ('ent:proj:alpha', 'project', 'work:alpha', 'Alpha'), ('ent:proj:beta', 'project', 'work:beta', 'Beta'), ('ent:org:default-work', 'org', 'work:main', 'DefaultWork'), ('ent:org:catchall', 'org', 'work:main', 'CatchAll')",
      ).run();

      const body = "Stable document body exceeding eighty characters so content_sha256 is computed deterministically for Wave 1-0 L3 preservation testing.";
      const sha1 = "a".repeat(64);
      const blobKey1 = `work/aa/${sha1}`;

      const ctx1 = createIngestContext(db, cfg, root, {});
      upsertArtifactFull(ctx1, {
        id: "art:doc:l3test",
        kind: "markdown",
        category: "wiki_note",
        domain: "work:alpha",
        entityId: "ent:proj:alpha",
        mountId: "docs",
        uri: "/tmp/fictional/l3test.md",
        title: "Alpha Spec",
        summary: "Summary",
        mtime: 1000,
        bytes: 512,
        text: body,
        headings: ["Alpha Spec"],
        docClass: "tech_spec",
        docClassConfidence: 0.92,
        entityConfidence: 0.89,
        classificationSource: "l3_llm",
        classificationReason: "L3 matched alpha architecture",
        inboxState: "none",
        blob: {
          blobKey: blobKey1,
          blobSha256: sha1,
          blobEncoding: "identity",
          blobBytes: 512,
          originalBytes: 512,
          blobMime: "text/markdown",
          vaultStatus: "stored",
        },
      });

      // 1. Re-upsert via upsertArtifactFull with null entity + empty blob -> preserves L3 (artifacts + chunks) AND all 7 Vault columns!
      const ctx2 = createIngestContext(db, cfg, root, {});
      upsertArtifactFull(ctx2, {
        id: "art:doc:l3test",
        kind: "markdown",
        category: "wiki_note",
        domain: "work:main",
        entityId: null,
        mountId: "docs",
        uri: "/tmp/fictional/l3test.md",
        title: "Alpha Spec",
        summary: "Summary",
        mtime: 1001,
        bytes: 512,
        text: body,
        headings: ["Alpha Spec"],
      });

      const afterWeakNull = db
        .prepare(
          "SELECT domain, entity_id, doc_class, doc_class_confidence, entity_confidence, classification_source, classification_reason, inbox_state, blob_key, blob_sha256, blob_encoding, blob_bytes, original_bytes, blob_mime, vault_status, origin_node FROM artifacts WHERE id = 'art:doc:l3test'",
        )
        .get() as Record<string, unknown>;
      assert.equal(afterWeakNull.entity_id, "ent:proj:alpha");
      assert.equal(afterWeakNull.domain, "work:alpha");
      assert.equal(afterWeakNull.doc_class, "tech_spec");
      assert.equal(afterWeakNull.doc_class_confidence, 0.92);
      assert.equal(afterWeakNull.entity_confidence, 0.89);
      assert.equal(afterWeakNull.classification_source, "l3_llm");
      assert.equal(afterWeakNull.classification_reason, "L3 matched alpha architecture");
      assert.equal(afterWeakNull.inbox_state, "none");
      assert.equal(afterWeakNull.blob_key, blobKey1);
      assert.equal(afterWeakNull.blob_sha256, sha1);
      assert.equal(afterWeakNull.blob_encoding, "identity");
      assert.equal(afterWeakNull.blob_bytes, 512);
      assert.equal(afterWeakNull.original_bytes, 512);
      assert.equal(afterWeakNull.blob_mime, "text/markdown");
      assert.equal(afterWeakNull.vault_status, "stored");
      assert.equal(afterWeakNull.origin_node, "vps");

      const chunkRow = db
        .prepare("SELECT entity_id, domain FROM chunks WHERE artifact_id = 'art:doc:l3test' LIMIT 1")
        .get() as { entity_id: string; domain: string };
      assert.equal(chunkRow.entity_id, "ent:proj:alpha");
      assert.equal(chunkRow.domain, "work:alpha");

      // 2. Re-upsert via upsertArtifactFull with catch-all entity -> STILL preserves L3!
      const ctx3 = createIngestContext(db, cfg, root, {});
      upsertArtifactFull(ctx3, {
        id: "art:doc:l3test",
        kind: "markdown",
        category: "wiki_note",
        domain: "work:main",
        entityId: "ent:org:catchall",
        mountId: "docs",
        uri: "/tmp/fictional/l3test.md",
        title: "Alpha Spec",
        summary: "Summary",
        mtime: 1002,
        bytes: 512,
        text: body,
        headings: ["Alpha Spec"],
      });
      const afterCatchAll = db
        .prepare("SELECT entity_id, classification_source, doc_class FROM artifacts WHERE id = 'art:doc:l3test'")
        .get() as Record<string, unknown>;
      assert.equal(afterCatchAll.entity_id, "ent:proj:alpha");
      assert.equal(afterCatchAll.classification_source, "l3_llm");
      assert.equal(afterCatchAll.doc_class, "tech_spec");

      // 3. Direct SQL caller with incoming_is_weak = 1 & empty origin_node -> SQLite ON CONFLICT preserves L3 + Vault + origin_node!
      const currentContentSha = String(
        (db.prepare("SELECT content_sha256 FROM artifacts WHERE id = 'art:doc:l3test'").get() as { content_sha256: string })
          .content_sha256,
      );
      ctx3.st.insertArtifact.run({
        id: "art:doc:l3test",
        kind: "markdown",
        category: "wiki_note",
        domain: "work:main",
        entity_id: "ent:org:default-work",
        mount_id: "docs",
        uri: "/tmp/fictional/l3test.md",
        title: "Alpha Spec",
        summary: "Summary",
        mtime: 1003,
        bytes: 512,
        parsed_chars: body.length,
        headings_json: "[]",
        parse_status: "ok",
        parse_note: "",
        content_sha256: currentContentSha,
        duplicate_of: null,
        last_seen_run: "run_direct",
        sensitivity: "public_work",
        doc_class: "research_ref",
        doc_class_confidence: 0.55,
        entity_confidence: 0.5,
        classification_source: "l2_rule",
        classification_reason: "",
        inbox_state: "pending",
        doc_family_id: "",
        version_rank: "{}",
        version_label: "",
        lifecycle_status: "canonical",
        lifecycle_source: "auto",
        superseded_by: null,
        blob_key: "",
        blob_sha256: "",
        blob_encoding: "identity",
        blob_bytes: 0,
        original_bytes: 0,
        blob_mime: "",
        vault_status: "none",
        origin_node: "",
        incoming_is_weak: 1,
        has_explicit_lifecycle: 0,
        force_vault_update: 0,
      });
      const afterDirectWeak = db
        .prepare("SELECT entity_id, domain, doc_class, classification_source, inbox_state, blob_key, origin_node FROM artifacts WHERE id = 'art:doc:l3test'")
        .get() as Record<string, unknown>;
      assert.equal(afterDirectWeak.entity_id, "ent:proj:alpha");
      assert.equal(afterDirectWeak.domain, "work:alpha");
      assert.equal(afterDirectWeak.doc_class, "tech_spec");
      assert.equal(afterDirectWeak.classification_source, "l3_llm");
      assert.equal(afterDirectWeak.inbox_state, "none");
      assert.equal(afterDirectWeak.blob_key, blobKey1);
      assert.equal(afterDirectWeak.origin_node, "vps");

      // 4. Strong incoming entity (non-catch-all) overwrites L3 cleanly
      const ctx4 = createIngestContext(db, cfg, root, {});
      upsertArtifactFull(ctx4, {
        id: "art:doc:l3test",
        kind: "markdown",
        category: "wiki_note",
        domain: "work:beta",
        entityId: "ent:proj:beta",
        mountId: "docs",
        uri: "/tmp/fictional/l3test.md",
        title: "Alpha Spec",
        summary: "Summary",
        mtime: 1004,
        bytes: 512,
        text: body,
        headings: ["Alpha Spec"],
      });
      const afterStrong = db
        .prepare("SELECT entity_id, domain, classification_source FROM artifacts WHERE id = 'art:doc:l3test'")
        .get() as Record<string, unknown>;
      assert.equal(afterStrong.entity_id, "ent:proj:beta");
      assert.equal(afterStrong.domain, "work:beta");
      assert.equal(afterStrong.classification_source, "l2_rule");

      // 5. Sensitivity never downgrades private_self even via direct SQL ON CONFLICT
      db.prepare("UPDATE artifacts SET sensitivity = 'private_self' WHERE id = 'art:doc:l3test'").run();
      ctx4.st.insertArtifact.run({
        id: "art:doc:l3test",
        kind: "markdown",
        category: "wiki_note",
        domain: "work:beta",
        entity_id: "ent:proj:beta",
        mount_id: "docs",
        uri: "/tmp/fictional/l3test.md",
        title: "Alpha Spec",
        summary: "Summary",
        mtime: 1005,
        bytes: 512,
        parsed_chars: body.length,
        headings_json: "[]",
        parse_status: "ok",
        parse_note: "",
        content_sha256: currentContentSha,
        duplicate_of: null,
        last_seen_run: "run_sens",
        sensitivity: "public_work",
        doc_class: "tech_spec",
        doc_class_confidence: 1,
        entity_confidence: 1,
        classification_source: "l2_rule",
        classification_reason: "",
        inbox_state: "none",
        doc_family_id: "",
        version_rank: "{}",
        version_label: "",
        lifecycle_status: "canonical",
        lifecycle_source: "auto",
        superseded_by: null,
        blob_key: "",
        blob_sha256: "",
        blob_encoding: "identity",
        blob_bytes: 0,
        original_bytes: 0,
        blob_mime: "",
        vault_status: "none",
        origin_node: "",
        incoming_is_weak: 0,
        has_explicit_lifecycle: 0,
        force_vault_update: 0,
      });
      const sensRow = db
        .prepare("SELECT sensitivity FROM artifacts WHERE id = 'art:doc:l3test'")
        .get() as { sensitivity: string };
      assert.equal(sensRow.sensitivity, "private_self");
    } finally {
      db.close();
    }
  });

  it("enforces privacy escalation re-archival: private_self never stays mapped to work/* or sessions/* vault key", () => {
    const root = makeTempDir("kb-w1-priv-esc-");
    const cfg = makeMinimalConfig(root);
    const db = openDb(":memory:");
    try {
      const shaLocal = "b".repeat(64);
      const shaOnline = "c".repeat(64);
      const shaSession = "d".repeat(64);
      const ctx = createIngestContext(db, cfg, root, {});

      // Local file escalated to private_self after Phase 1 uploaded work/* -> rewrites to personal/* pending + queues upload
      upsertArtifactFull(ctx, {
        id: "art:local:esc",
        kind: "markdown",
        category: "wiki_note",
        domain: "study:personal",
        entityId: null,
        mountId: "docs",
        uri: "/tmp/fictional/secret.md",
        title: "Secret Note",
        summary: "Private",
        mtime: 1000,
        bytes: 200,
        text: "Private text",
        headings: [],
        blob: {
          blobKey: `work/bb/${shaLocal}`,
          blobSha256: shaLocal,
          blobEncoding: "identity",
          blobBytes: 200,
          originalBytes: 200,
          blobMime: "text/markdown",
          vaultStatus: "stored",
        },
      });
      const localRow = db
        .prepare("SELECT sensitivity, blob_key, vault_status FROM artifacts WHERE id = 'art:local:esc'")
        .get() as { sensitivity: string; blob_key: string; vault_status: string };
      assert.equal(localRow.sensitivity, "private_self");
      assert.equal(localRow.blob_key, `personal/bb/${shaLocal}`);
      assert.equal(localRow.vault_status, "pending");
      const qRow = db
        .prepare("SELECT blob_key, artifact_id, source_path, is_spool, sensitivity FROM vault_upload_queue WHERE artifact_id = 'art:local:esc'")
        .get() as Record<string, unknown>;
      assert.equal(qRow.blob_key, `personal/bb/${shaLocal}`);
      assert.equal(qRow.source_path, "/tmp/fictional/secret.md");
      assert.equal(qRow.is_spool, 0);
      assert.equal(qRow.sensitivity, "private_self");

      // Session digest archived under plaintext sessions/*.jsonl.gz escalated to private_self -> rewrites to personal/* pending + gzip queue entry
      upsertArtifactFull(ctx, {
        id: "art:session:claude:esc",
        kind: "session_digest",
        category: "ai_output",
        domain: "study:personal",
        entityId: null,
        mountId: "sessions:claude",
        uri: "/tmp/fictional/session-esc.jsonl",
        title: "Private Session",
        summary: "Session",
        mtime: 1000,
        bytes: 4096,
        text: "Private session digest",
        headings: [],
        blob: {
          blobKey: `sessions/dd/${shaSession}.jsonl.gz`,
          blobSha256: shaSession,
          blobEncoding: "gzip",
          blobBytes: 1024,
          originalBytes: 4096,
          blobMime: "application/x-ndjson",
          vaultStatus: "stored",
        },
      });
      const sessRow = db
        .prepare("SELECT sensitivity, blob_key, vault_status FROM artifacts WHERE id = 'art:session:claude:esc'")
        .get() as { sensitivity: string; blob_key: string; vault_status: string };
      assert.equal(sessRow.sensitivity, "private_self");
      assert.equal(sessRow.blob_key, `personal/dd/${shaSession}`);
      assert.equal(sessRow.vault_status, "pending");
      const sessQ = db
        .prepare("SELECT blob_key, encoding, is_spool, sensitivity FROM vault_upload_queue WHERE artifact_id = 'art:session:claude:esc'")
        .get() as Record<string, unknown>;
      assert.equal(sessQ.blob_key, `personal/dd/${shaSession}`);
      assert.equal(sessQ.encoding, "gzip");
      assert.equal(sessQ.is_spool, 0);
      assert.equal(sessQ.sensitivity, "private_self");

      // Non-local (feishu://) escalated to private_self -> clears blob_key='' + vault_status='pending'
      upsertArtifactFull(ctx, {
        id: "art:online:feishu:dm:1",
        kind: "feishu_dm",
        category: "online_source",
        domain: "work:main",
        entityId: null,
        mountId: "online:feishu",
        uri: "feishu://dm/1",
        title: "DM",
        summary: "DM",
        mtime: 1000,
        bytes: 120,
        text: "DM body",
        headings: [],
        blob: {
          blobKey: `work/cc/${shaOnline}`,
          blobSha256: shaOnline,
          blobEncoding: "identity",
          blobBytes: 120,
          originalBytes: 120,
          blobMime: "application/json",
          vaultStatus: "stored",
        },
      });
      const onlineRow = db
        .prepare("SELECT sensitivity, blob_key, vault_status FROM artifacts WHERE id = 'art:online:feishu:dm:1'")
        .get() as { sensitivity: string; blob_key: string; vault_status: string };
      assert.equal(onlineRow.sensitivity, "private_self");
      assert.equal(onlineRow.blob_key, "");
      assert.equal(onlineRow.vault_status, "pending");

      // enqueueFile with vault enabled + legacy 35 MiB maxFileBytes admits 40-500 MiB normally and tags >500 MiB metadata-only
      const vaultCfg = makeMinimalConfig(root, {
        maxFileBytes: 35_000_000,
        vault: { driver: "file", maxOriginalBytes: 524_288_000 },
      });
      const vCtx = createIngestContext(db, vaultCfg, root, {});
      enqueueFile(vCtx, {
        id: "art:mid",
        uri: "/tmp/fictional/100mb.pdf",
        mountId: "docs",
        domain: "work:main",
        entityId: null,
        category: "office_doc",
        mtime: 1000,
        bytes: 100_000_000,
        ext: ".pdf",
      });
      enqueueFile(vCtx, {
        id: "art:huge",
        uri: "/tmp/fictional/600mb.pdf",
        mountId: "docs",
        domain: "work:main",
        entityId: null,
        category: "office_doc",
        mtime: 1000,
        bytes: 600_000_000,
        ext: ".pdf",
      });
      assert.equal(vCtx.pendingFiles.length, 2);
      assert.equal(vCtx.pendingFiles[0]!.skipVaultReason, undefined);
      assert.equal(vCtx.pendingFiles[1]!.skipVaultReason, "exceeds_500mb_vault_cap");
    } finally {
      db.close();
    }
  });
});

describe("Wave 1-0.3: artifact_versions revert-safe upsert & 20-row retention cap", () => {
  it("handles shaA -> shaB -> shaA revert cleanly and caps unpinned rows at 20 while preserving pinned rows", () => {
    const root = makeTempDir("kb-w1-artver-");
    const cfg = makeMinimalConfig(root);
    const db = openDb(":memory:");
    try {
      const ctx = createIngestContext(db, cfg, root, {});
      const aid = "art:doc:rev";
      const shaA = "1".repeat(64);
      const shaB = "2".repeat(64);

      const v1 = recordArtifactVersion(ctx, {
        artifactId: aid,
        blobKey: `work/11/${shaA}`,
        blobSha256: shaA,
        blobEncoding: "identity",
        blobBytes: 100,
        originalBytes: 100,
        mtime: 1000,
        title: "Doc v1",
      });
      assert.equal(v1, 1);

      // Re-recording the same latest sha does not inflate version_no
      const v1Again = recordArtifactVersion(ctx, {
        artifactId: aid,
        blobKey: `work/11/${shaA}`,
        blobSha256: shaA,
        blobEncoding: "identity",
        blobBytes: 100,
        originalBytes: 100,
        mtime: 1000,
        title: "Doc v1",
      });
      assert.equal(v1Again, 1);

      const v2 = recordArtifactVersion(ctx, {
        artifactId: aid,
        blobKey: `work/22/${shaB}`,
        blobSha256: shaB,
        blobEncoding: "identity",
        blobBytes: 120,
        originalBytes: 120,
        mtime: 2000,
        title: "Doc v2",
      });
      assert.equal(v2, 2);

      // Revert back to shaA -> bumps version_no to 3 via ON CONFLICT DO UPDATE (zero UNIQUE error)
      const v3 = recordArtifactVersion(ctx, {
        artifactId: aid,
        blobKey: `work/11/${shaA}`,
        blobSha256: shaA,
        blobEncoding: "identity",
        blobBytes: 100,
        originalBytes: 100,
        mtime: 3000,
        title: "Doc reverted to v1",
      });
      assert.equal(v3, 3);

      const revRows = db
        .prepare("SELECT version_no, blob_sha256, title FROM artifact_versions WHERE artifact_id = ? ORDER BY version_no DESC")
        .all(aid) as unknown as { version_no: number; blob_sha256: string; title: string }[];
      assert.equal(revRows.length, 2);
      assert.equal(revRows[0]!.version_no, 3);
      assert.equal(revRows[0]!.blob_sha256, shaA);
      assert.equal(revRows[0]!.title, "Doc reverted to v1");
      assert.equal(revRows[1]!.version_no, 2);
      assert.equal(revRows[1]!.blob_sha256, shaB);

      // Pin both early rows, then push 25 new unpinned versions -> 2 pinned + latest 20 unpinned = 22 rows total
      db.prepare("UPDATE artifact_versions SET pinned = 1 WHERE artifact_id = ?").run(aid);
      for (let i = 1; i <= 25; i++) {
        const hex = i.toString(16).padStart(2, "0");
        const sha = `a0${hex}${"0".repeat(60)}`;
        recordArtifactVersion(ctx, {
          artifactId: aid,
          blobKey: `work/a0/${sha}`,
          blobSha256: sha,
          blobEncoding: "identity",
          blobBytes: 100 + i,
          originalBytes: 100 + i,
          mtime: 4000 + i,
          title: `Doc unpinned #${i}`,
        });
      }

      const pinnedCount = Number(
        (
          db.prepare("SELECT COUNT(*) AS n FROM artifact_versions WHERE artifact_id = ? AND pinned = 1").get(aid) as {
            n: number;
          }
        ).n,
      );
      const unpinnedRows = db
        .prepare("SELECT version_no, title FROM artifact_versions WHERE artifact_id = ? AND pinned = 0 ORDER BY version_no ASC")
        .all(aid) as unknown as { version_no: number; title: string }[];
      assert.equal(pinnedCount, 2, "pinned versions must never be pruned");
      assert.equal(unpinnedRows.length, 20, "unpinned versions must be capped at 20");
      assert.equal(unpinnedRows[0]!.title, "Doc unpinned #6", "oldest 5 unpinned versions should be pruned");
      assert.equal(unpinnedRows[19]!.title, "Doc unpinned #25", "newest unpinned version must be retained");
    } finally {
      db.close();
    }
  });
});

describe("Wave 1-0.4: pruneVanished origin_node isolation", () => {
  it("prunes only vanished rows belonging to the running node and isolates 30% breaker denominator per origin_node", async () => {
    const root = makeTempDir("kb-w1-origin-prune-");
    const docsDir = join(root, "docs");
    mkdirSync(docsDir, { recursive: true });
    for (let i = 1; i <= 4; i++) {
      writeFileSync(join(docsDir, `vps-${i}.md`), `# VPS Doc ${i}\nVPS_ORIGIN_BODY_${i}\n`, "utf8");
    }

    const cfg = makeMinimalConfig(root, {
      sync: { mode: "authority", nodeId: "vps" },
      wikiMounts: [{ id: "shared-docs", path: docsDir, defaultDomain: "work:main", category: "wiki_note" }],
    });
    const db = openDb(cfg.dbPath);
    try {
      // Run 1: ingest 4 VPS docs -> all stamped with origin_node = 'vps'
      const s1 = await runIngest(db, cfg, root, { skipOnline: true });
      assert.equal(s1.artifacts, 4);
      const vpsOrigins = db
        .prepare("SELECT DISTINCT origin_node FROM artifacts")
        .all() as unknown as { origin_node: string }[];
      assert.deepEqual(vpsOrigins.map((r) => r.origin_node), ["vps"]);

      // Seed 4 Mac edge-synced artifacts in the SAME mount_id ('shared-docs') with origin_node = 'mac-edge-1'
      const insMac = db.prepare(`
        INSERT INTO artifacts(id, kind, category, domain, entity_id, mount_id, uri, title, mtime, bytes, parsed_chars, last_seen_run, sensitivity, origin_node)
        VALUES (?, 'markdown', 'wiki_note', 'work:main', NULL, 'shared-docs', ?, ?, 1000, 50, 50, 'run_mac_1', 'public_work', 'mac-edge-1')
      `);
      for (let i = 1; i <= 4; i++) {
        insMac.run(`art:shared-docs:mac-${i}.md`, `/Users/fictional/docs/mac-${i}.md`, `Mac Doc ${i}`);
      }

      // Delete 1 of 4 VPS docs (25% <= 30% of VPS scope) -> prunes ONLY the 1 vanished VPS doc, preserving ALL 4 Mac rows!
      unlinkSync(join(docsDir, "vps-4.md"));
      const s2 = await runIngest(db, cfg, root, { skipOnline: true });
      assert.equal(s2.prunedVanished, 1);
      assert.deepEqual(s2.pruneCircuitBreakers, []);
      const macCountAfter = Number(
        (db.prepare("SELECT COUNT(*) AS n FROM artifacts WHERE origin_node = 'mac-edge-1'").get() as { n: number }).n,
      );
      const vpsCountAfter = Number(
        (db.prepare("SELECT COUNT(*) AS n FROM artifacts WHERE origin_node = 'vps'").get() as { n: number }).n,
      );
      assert.equal(macCountAfter, 4, "VPS ingest must NEVER prune mac-edge-1 artifacts");
      assert.equal(vpsCountAfter, 3);

      // Delete 2 of 3 remaining VPS docs (66.7% > 30% of VPS scope; if Mac's 4 rows leaked into denominator, 2/7 = 28.6% would NOT trip!)
      unlinkSync(join(docsDir, "vps-2.md"));
      unlinkSync(join(docsDir, "vps-3.md"));
      const s3 = await runIngest(db, cfg, root, { skipOnline: true });
      assert.equal(s3.prunedVanished, 0, "VPS 2/3 vanished must trip 30% breaker independently of mac-edge-1 rows");
      assert.equal(s3.pruneCircuitBreakers.length, 1);
      assert.equal(s3.pruneCircuitBreakers[0]!.priorCount, 3);
      assert.equal(s3.pruneCircuitBreakers[0]!.vanishedCount, 2);
      const macStill4 = Number(
        (db.prepare("SELECT COUNT(*) AS n FROM artifacts WHERE origin_node = 'mac-edge-1'").get() as { n: number }).n,
      );
      assert.equal(macStill4, 4);

      // Verify pruneVanished records deleted IDs into ctx.prunedArtifactIds for downstream curation hooks
      const directCtx = createIngestContext(db, cfg, root, { allowMassPrune: true }, { runId: "run_record_pruned" });
      directCtx.completedScopes.add("shared-docs");
      const pRes = pruneVanished(directCtx);
      assert.equal(pRes.prunedVanished, 3);
      assert.equal(directCtx.prunedArtifactIds.size, 3);
      assert.equal(directCtx.prunedArtifactIds.has("art:shared-docs:vps-1.md"), true);
      assert.equal(directCtx.prunedArtifactIds.has("art:shared-docs:mac-1.md"), false);
    } finally {
      db.close();
    }
  });
});

describe("Wave 1-0.5: Vault contracts, stub exports & import-check boundary", () => {
  it("validates VAULT_KEY_RE, expectedUtev1Size (including 0-byte), VaultDecryptRequiredError, and stub exports", async () => {
    const hex64 = "0123456789abcdef".repeat(4);
    assert.equal(VAULT_KEY_RE.test(`work/01/${hex64}`), true);
    assert.equal(VAULT_KEY_RE.test(`personal/01/${hex64}`), true);
    assert.equal(VAULT_KEY_RE.test(`sessions/01/${hex64}.jsonl.gz`), true);
    assert.equal(VAULT_KEY_RE.test(`preview/${hex64}.pdf`), true);
    assert.equal(VAULT_KEY_RE.test(`personal/../${hex64}`), false);
    assert.equal(VAULT_KEY_RE.test(`other/01/${hex64}`), false);
    assert.equal(VAULT_KEY_RE.test(`work/01/short`), false);

    assert.equal(expectedUtev1Size(0), 80);
    assert.equal(expectedUtev1Size(1), 80 + 1 + 20);
    assert.equal(expectedUtev1Size(UTEV1_CHUNK_SIZE), 80 + UTEV1_CHUNK_SIZE + 20);
    assert.equal(expectedUtev1Size(UTEV1_CHUNK_SIZE + 1), 80 + UTEV1_CHUNK_SIZE + 1 + 40);

    const s3Ro = createReadOnlyBlobStore({ driver: "s3" });
    await assert.rejects(
      () => s3Ro.getRange(`personal/01/${hex64}`, 0, 64),
      VaultDecryptRequiredError,
    );
    await assert.rejects(
      () => s3Ro.getStream(`personal/01/${hex64}`, { decrypt: false }),
      VaultDecryptRequiredError,
    );

    assert.equal(DOC_CLASSES.length, 8);
    assert.equal(LIFECYCLE_STATUSES.length, 4);
    assert.equal(KB_TOOLS.length, 11);
    assert.ok(KB_TOOLS.includes("kb_evidence_bundle"));

    const db = openDb(":memory:");
    try {
      assert.equal(queryKbDocs(db).total, 0);
      assert.equal(getKbDocDetail(db, "art:none"), null);
      assert.equal(resolveArtifactBlob(db, "art:none"), null);
      assert.deepEqual(getL3Candidates(db), []);
      assert.equal(getEntityEvidenceBundle(db, "ent:none").docs.length, 0);
      assert.equal(applyL3Results(db, []).applied, 0);
      assert.throws(() => applyDocMetaOverride(db, { artifact_id: "art:none" }), DocMetaError);
    } finally {
      db.close();
    }
  });
});
