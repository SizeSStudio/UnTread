// Wave 3 Node & Edge Sync unit/integration tests (Rev 3 §4.1–4.3):
// 1. VPS local-node commitStagedBlob (personal/* UTEV1 raw/gzip/0-byte, staging_id path traversal & symlink guards)
// 2. VPS applyDeltaInTx & verifyDeltaBlobsBeforeTx (409 missing_blobs atomicity without logging batch_id,
//    duplicate batch_id idempotency, cross-origin_node isolation, L1 human_overrides preservation, scoped deletes)
// 3. Mac Edge Sync Client & Persistent Offline Outbox (`edge-outbox.sqlite` survives restart, drains FIFO on reconnect,
//    handles 409 missing_blobs re-upload retry with same batch_id, exponential backoff 2s->10s->30s->60s,
//    multi-chunk upload with offset resume, and sync.mode="edge" online-source lock)
// 4. Migration script CLI `--dry-run` smoke validation (zero hardcoded hosts/domains)
// 100% synthetic/fictional data.
import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, it } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { gzipSync } from "node:zlib";
import {
  ApplyDeltaError,
  applyDeltaInTx,
  applyDocMetaOverride,
  CommitBlobError,
  commitStagedBlob,
  isDeltaBatchApplied,
  loadKbConfig,
  openDb,
  verifyDeltaBlobsBeforeTx,
  type DeltaUpsertItem,
} from "../../kb/src/index.ts";
import { encryptFileToUtev1, UTEV1_FLAG_RAW } from "../../kb/src/vault/envelope.ts";
import { createBlobStore } from "../../kb/src/vault/store.ts";
import { expectedUtev1Size } from "../../kb/src/vault/types.ts";
import { createNodeKb } from "../src/kb.ts";
import {
  createKbEdgeSync,
  EDGE_SYNC_BACKOFF_MS,
  EDGE_SYNC_MAX_422_RETRIES,
  resolveLocalBlobFile,
  type EdgeHubRequest,
} from "../src/kb-edge-sync.ts";

const execFileAsync = promisify(execFile);
const MIGRATE_SCRIPT_PATH = fileURLToPath(new URL("../../scripts/migrate-kb-to-vps.ts", import.meta.url));

const cleanups: (() => Promise<void> | void)[] = [];
afterEach(async () => {
  for (const fn of cleanups.splice(0).reverse()) {
    await fn();
  }
});

function sha256Hex(buf: Buffer | string): string {
  return createHash("sha256").update(buf).digest("hex");
}

function makeDeltaItem(overrides: Partial<DeltaUpsertItem> & { artifact_id: string }): DeltaUpsertItem {
  const body = `# ${overrides.title ?? "Doc"}\n\nSynthetic text for ${overrides.artifact_id}\n`;
  return {
    kind: "markdown",
    category: "repo_doc",
    domain: "work:acme",
    entity_id: "ent:aurora",
    mount_id: "mount:mac-local",
    uri: `/Users/synthetic/workspace/${overrides.artifact_id.replace(/[^a-z0-9._-]/gi, "_")}.md`,
    title: "Synthetic Note",
    summary: "Synthetic summary",
    mtime: 1_760_000_000_000,
    bytes: Buffer.byteLength(body),
    headings: ["Synthetic Note"],
    parse_status: "ok",
    parse_note: "",
    content_sha256: sha256Hex(body).slice(0, 16),
    sensitivity: "public_work",
    blob_key: "",
    blob_sha256: "",
    original_bytes: Buffer.byteLength(body),
    payload_bytes: Buffer.byteLength(body),
    payload_encoding: "identity",
    blob_mime: "text/markdown; charset=utf-8",
    chunks: [{ ord: 0, heading: "Synthetic Note", raw_text: body, est_tokens: 18 }],
    ...overrides,
  };
}

describe("Wave 3 VPS Local-Node commitStagedBlob & applyDelta", () => {
  it("encrypts personal/* with UTEV1 (raw, gzip & 0-byte), dedupes cleanly, and rejects staging_id path traversal & symlinks", async () => {
    const root = mkdtempSync(join(tmpdir(), "ut-node-commit-"));
    cleanups.push(() => rmSync(root, { recursive: true, force: true }));
    const stagingDir = join(root, "kb-incoming");
    const vaultDir = join(root, "vault");
    const spoolDir = join(root, "spool");
    mkdirSync(stagingDir, { recursive: true });
    const kekB64 = randomBytes(32).toString("base64");
    const getSecret = (k: string) => (k === "UT_VAULT_PERSONAL_KEY" ? kekB64 : undefined);
    const store = createBlobStore({ driver: "file", localDir: vaultDir, spoolDir }, { getSecret });
    cleanups.push(() => store.close?.());

    // 1. Raw personal/* roundtrip (flags = 0x01)
    const rawPlain = Buffer.from("strictly private personal journal content", "utf8");
    const rawSha = sha256Hex(rawPlain);
    const rawKey = `personal/${rawSha.slice(0, 2)}/${rawSha}`;
    const rawStagingId = `${"1".repeat(12)}-${rawSha}`;
    writeFileSync(join(stagingDir, `.tmp-${rawStagingId}`), rawPlain);

    const r1 = await commitStagedBlob({
      stagingDir,
      staging_id: rawStagingId,
      vault_key: rawKey,
      transfer_sha256: rawSha,
      original_sha256: rawSha,
      payload_bytes: rawPlain.length,
      payload_encoding: "identity",
      blobStore: store,
      getSecret,
      spoolDir,
    });
    assert.equal(r1.ok, true);
    assert.equal(r1.blob_encoding, "aes256gcm");
    assert.equal(r1.stored_bytes, expectedUtev1Size(rawPlain.length));
    assert.equal(r1.skipped_duplicate, false);

    // Decrypt back byte-exact
    const dec1 = await store.getRange(rawKey, 0, rawPlain.length, { decrypt: true });
    assert.deepEqual(dec1.data, rawPlain);
    assert.equal(dec1.total, rawPlain.length);

    // Second commit is deduped cleanly
    const r1Dup = await commitStagedBlob({
      stagingDir,
      staging_id: rawStagingId,
      vault_key: rawKey,
      transfer_sha256: rawSha,
      original_sha256: rawSha,
      payload_bytes: rawPlain.length,
      payload_encoding: "identity",
      blobStore: store,
      getSecret,
      spoolDir,
    });
    assert.equal(r1Dup.skipped_duplicate, true);
    assert.equal(r1Dup.stored_bytes, expectedUtev1Size(rawPlain.length));

    // 2. 0-byte personal/* roundtrip (UTEV1 header-only = 80 bytes)
    const zeroBuf = Buffer.alloc(0);
    const zeroSha = sha256Hex(zeroBuf);
    const zeroKey = `personal/${zeroSha.slice(0, 2)}/${zeroSha}`;
    const zeroStagingId = `${"2".repeat(12)}-${zeroSha}`;
    writeFileSync(join(stagingDir, `.tmp-${zeroStagingId}`), zeroBuf);

    const rZero = await commitStagedBlob({
      stagingDir,
      staging_id: zeroStagingId,
      vault_key: zeroKey,
      transfer_sha256: zeroSha,
      original_sha256: zeroSha,
      payload_bytes: 0,
      payload_encoding: "identity",
      blobStore: store,
      getSecret,
      spoolDir,
    });
    assert.equal(rZero.stored_bytes, 80);
    assert.equal(rZero.blob_encoding, "aes256gcm");
    const decZero = await store.getRange(zeroKey, 0, 1024, { decrypt: true });
    assert.equal(decZero.data.length, 0);
    assert.equal(decZero.total, 0);

    // 3. Reject staging_id path traversal
    for (const badId of ["../etc/passwd", "../../secret", "abc/def", "not-valid-id"]) {
      await assert.rejects(
        () =>
          commitStagedBlob({
            stagingDir,
            staging_id: badId,
            vault_key: rawKey,
            transfer_sha256: rawSha,
            original_sha256: rawSha,
            payload_bytes: rawPlain.length,
            payload_encoding: "identity",
            blobStore: store,
            getSecret,
            spoolDir,
          }),
        (err: unknown) => err instanceof CommitBlobError && err.status === 400 && err.code === "invalid_request",
      );
    }

    // 4. Reject symlink staged file
    const symTarget = join(root, "outside-secret.txt");
    writeFileSync(symTarget, rawPlain);
    const symStagingId = `${"3".repeat(12)}-${rawSha}`;
    symlinkSync(symTarget, join(stagingDir, `.tmp-${symStagingId}`));
    await assert.rejects(
      () =>
        commitStagedBlob({
          stagingDir,
          staging_id: symStagingId,
          vault_key: rawKey,
          transfer_sha256: rawSha,
          original_sha256: rawSha,
          payload_bytes: rawPlain.length,
          payload_encoding: "identity",
          blobStore: store,
          getSecret,
          spoolDir,
        }),
      (err: unknown) => err instanceof CommitBlobError && err.status === 400 && err.code === "invalid_request",
    );
  });

  it("enforces atomic 409 missing_blobs, preserves L1 human_overrides, isolates origin_node, and re-elects families on scoped delete", async () => {
    const root = mkdtempSync(join(tmpdir(), "ut-node-delta-"));
    cleanups.push(() => rmSync(root, { recursive: true, force: true }));
    const dbPath = join(root, "kb.sqlite");
    const vaultDir = join(root, "vault");
    const db = openDb(dbPath);
    cleanups.push(() => db.close());

    const nowIso = new Date().toISOString();
    db.prepare(
      "INSERT INTO entities(id, kind, domain, name, summary, aliases_json, meta_json, source, updated_at) VALUES(?,?,?,?,?,?,?,?,?)",
    ).run("ent:aurora", "project", "work:acme", "Aurora", "Main", "[]", "{}", "seed", nowIso);
    db.prepare(
      "INSERT INTO entities(id, kind, domain, name, summary, aliases_json, meta_json, source, updated_at) VALUES(?,?,?,?,?,?,?,?,?)",
    ).run("ent:orion", "project", "work:acme", "Orion", "Override target", "[]", "{}", "seed", nowIso);

    // Seed an existing VPS-owned artifact that edge nodes must NEVER touch
    db.prepare(
      `INSERT INTO artifacts(id, kind, category, domain, entity_id, mount_id, uri, title, summary, mtime, bytes, last_seen_run, origin_node)
       VALUES ('art:vps:owned', 'markdown', 'repo_doc', 'work:acme', 'ent:aurora', 'mount:vps', '/srv/vps/doc.md', 'VPS Doc', 's', 1000, 10, 'r1', 'vps')`,
    ).run();

    const store = createBlobStore({ driver: "file", localDir: vaultDir });
    cleanups.push(() => store.close?.());

    const b1 = Buffer.from("# Plan v1\n\nInitial version.\n", "utf8");
    const b1Sha = sha256Hex(b1);
    const b1Key = `work/${b1Sha.slice(0, 2)}/${b1Sha}`;
    await store.putBuffer(b1Key, b1);

    const b2 = Buffer.from("# Plan v2\n\nSecond version.\n", "utf8");
    const b2Sha = sha256Hex(b2);
    const b2Key = `work/${b2Sha.slice(0, 2)}/${b2Sha}`;

    // Verify BEFORE uploading b2 -> returns missing_blobs = [b2Key]
    const v1 = await verifyDeltaBlobsBeforeTx(
      [
        makeDeltaItem({
          artifact_id: "art:mac:plan-v1",
          uri: "/docs/plan_v1.md",
          title: "Plan v1",
          blob_key: b1Key,
          blob_sha256: b1Sha,
          original_bytes: b1.length,
          payload_bytes: b1.length,
        }),
        makeDeltaItem({
          artifact_id: "art:mac:plan-v2",
          uri: "/docs/plan_v2.md",
          title: "Plan v2",
          blob_key: b2Key,
          blob_sha256: b2Sha,
          original_bytes: b2.length,
          payload_bytes: b2.length,
        }),
      ],
      store,
    );
    assert.equal(v1.ok, false);
    if (!v1.ok) assert.deepEqual(v1.missing_blobs, [b2Key]);

    // Upload b2, verify succeeds
    await store.putBuffer(b2Key, b2);
    const upserts: DeltaUpsertItem[] = [
      makeDeltaItem({
        artifact_id: "art:mac:plan-v1",
        uri: "/docs/plan_v1.md",
        title: "Plan v1",
        blob_key: b1Key,
        blob_sha256: b1Sha,
        original_bytes: b1.length,
        payload_bytes: b1.length,
      }),
      makeDeltaItem({
        artifact_id: "art:mac:plan-v2",
        uri: "/docs/plan_v2.md",
        title: "Plan v2",
        blob_key: b2Key,
        blob_sha256: b2Sha,
        original_bytes: b2.length,
        payload_bytes: b2.length,
      }),
      makeDeltaItem({
        artifact_id: "art:vps:owned",
        title: "Edge Attempted Overwrite",
      }),
    ];
    const v2 = await verifyDeltaBlobsBeforeTx(upserts, store);
    assert.equal(v2.ok, true);
    if (!v2.ok) throw new Error("unreachable");

    const macOrigin = "d".repeat(64);
    const batch1 = randomUUID();
    const res1 = applyDeltaInTx(
      db,
      { batch_id: batch1, origin_node: macOrigin, upserts, deletes: [] },
      v2.verified,
    );
    assert.equal(res1.duplicate, false);
    assert.equal(res1.applied, 2);
    assert.deepEqual(res1.skipped_conflicts, ["art:vps:owned"]);
    assert.equal(isDeltaBatchApplied(db, batch1), true);

    // Family election: v2 is canonical, v1 is superseded by v2
    const life1 = (
      db
        .prepare("SELECT id, lifecycle_status, superseded_by FROM artifacts WHERE id IN ('art:mac:plan-v1', 'art:mac:plan-v2') ORDER BY id")
        .all() as { id: string; lifecycle_status: string; superseded_by: string | null }[]
    ).map((r) => ({ ...r }));
    assert.deepEqual(life1, [
      { id: "art:mac:plan-v1", lifecycle_status: "superseded", superseded_by: "art:mac:plan-v2" },
      { id: "art:mac:plan-v2", lifecycle_status: "canonical", superseded_by: null },
    ]);

    // Apply L1 human override on plan-v1 (reassign to ent:orion + doc_class=decision_final + pin_canonical)
    applyDocMetaOverride(db, {
      artifact_id: "art:mac:plan-v1",
      entity_id: "ent:orion",
      doc_class: "decision_final",
      pin_canonical: true,
    });

    // Edge pushes a content update for plan-v1 (claiming ent:aurora & no doc_class) -> L1 overrides MUST stay intact!
    const b1New = Buffer.from("# Plan v1 Updated\n\nMinor typo fix.\n", "utf8");
    const b1NewSha = sha256Hex(b1New);
    const b1NewKey = `work/${b1NewSha.slice(0, 2)}/${b1NewSha}`;
    await store.putBuffer(b1NewKey, b1New);
    const updItem = makeDeltaItem({
      artifact_id: "art:mac:plan-v1",
      uri: "/docs/plan_v1.md",
      title: "Plan v1 Updated",
      entity_id: "ent:aurora",
      mtime: 1_760_000_050_000,
      blob_key: b1NewKey,
      blob_sha256: b1NewSha,
      original_bytes: b1New.length,
      payload_bytes: b1New.length,
    });
    const vUpd = await verifyDeltaBlobsBeforeTx([updItem], store);
    assert.equal(vUpd.ok, true);
    if (!vUpd.ok) throw new Error("unreachable");

    const resUpd = applyDeltaInTx(
      db,
      { batch_id: randomUUID(), origin_node: macOrigin, upserts: [updItem], deletes: [] },
      vUpd.verified,
    );
    assert.equal(resUpd.applied, 1);

    const afterL1 = db
      .prepare("SELECT entity_id, doc_class, lifecycle_status, lifecycle_source, blob_sha256 FROM artifacts WHERE id = 'art:mac:plan-v1'")
      .get() as { entity_id: string; doc_class: string; lifecycle_status: string; lifecycle_source: string; blob_sha256: string };
    assert.equal(afterL1.entity_id, "ent:orion", "L1 entity_id override must be preserved");
    assert.equal(afterL1.doc_class, "decision_final", "L1 doc_class override must be preserved");
    assert.equal(afterL1.lifecycle_status, "canonical");
    assert.equal(afterL1.lifecycle_source, "human");
    assert.equal(afterL1.blob_sha256, b1NewSha, "New blob_sha256 must be applied");

    // In-place artifact_versions retained both revisions
    const verCnt = db
      .prepare("SELECT COUNT(*) AS n FROM artifact_versions WHERE artifact_id = 'art:mac:plan-v1'")
      .get() as { n: number };
    assert.equal(verCnt.n, 2);

    // Scoped delete: mac deletes plan-v2 cleanly; cannot delete VPS-owned doc
    const resDel = applyDeltaInTx(
      db,
      {
        batch_id: randomUUID(),
        origin_node: macOrigin,
        upserts: [],
        deletes: [
          { artifact_id: "art:mac:plan-v2", mount_id: "mount:mac-local" },
          { artifact_id: "art:vps:owned", mount_id: "mount:vps" },
        ],
      },
      new Map(),
    );
    assert.equal(resDel.deleted, 1);
    assert.deepEqual(resDel.skipped_conflicts, ["art:vps:owned"]);
    assert.equal(db.prepare("SELECT id FROM artifacts WHERE id = 'art:mac:plan-v2'").get(), undefined);
    assert.ok(db.prepare("SELECT id FROM artifacts WHERE id = 'art:vps:owned'").get());
  });
});

describe("Wave 3 Mac Edge Sync Client & Persistent Offline Outbox", () => {
  it("persists deltas across daemon restart in edge-outbox.sqlite, drains FIFO on reconnect, handles 409 retry with same batch_id, and applies exponential backoff", async () => {
    const root = mkdtempSync(join(tmpdir(), "ut-edge-sync-"));
    cleanups.push(() => rmSync(root, { recursive: true, force: true }));
    const dbPath = join(root, "kb.sqlite");
    const vaultDir = join(root, "vault");
    const outboxPath = join(root, "edge-outbox.sqlite");
    const cfgPath = join(root, "kb.json");
    const macDeviceId = "e".repeat(64);

    // Config with sync.mode = "edge" MUST unconditionally strip onlineSources!
    writeFileSync(
      cfgPath,
      JSON.stringify({
        dbPath,
        snapshotHtmlPath: join(root, "snap.html"),
        mcpLogPath: join(root, "mcp.jsonl"),
        sessionLookbackDays: 7,
        maxFileBytes: 5_000_000,
        excludePatterns: [],
        repoRoots: [],
        wikiMounts: [],
        agentLogSources: [],
        onlineSources: [{ id: "feishu", name: "Feishu", script: "scripts/fake.ts", enabled: true }],
        vault: { driver: "file", localDir: vaultDir },
        sync: { mode: "edge", nodeId: macDeviceId, batchSize: 1, outboxDbPath: outboxPath },
      }),
      "utf8",
    );
    const loaded = loadKbConfig(cfgPath)!;
    assert.deepEqual(loaded.cfg.onlineSources, [], "sync.mode=edge MUST force onlineSources=[]");

    // Seed local Mac kb.sqlite + local FileBlobStore with 2 local docs (work + personal) and 1 sneaky online row
    const db = openDb(dbPath);
    const localStore = createBlobStore({ driver: "file", localDir: vaultDir });
    const doc1Bytes = Buffer.from("# Mac Doc One\n\n" + "Alpha ".repeat(400), "utf8");
    const doc1Sha = sha256Hex(doc1Bytes);
    const doc1Key = `work/${doc1Sha.slice(0, 2)}/${doc1Sha}`;
    await localStore.putBuffer(doc1Key, doc1Bytes);

    const doc2Raw = Buffer.from('{"role":"user","text":"private offline note"}\n', "utf8");
    const doc2OrigSha = sha256Hex(doc2Raw);
    const doc2Gz = gzipSync(doc2Raw);
    const doc2Key = `personal/${doc2OrigSha.slice(0, 2)}/${doc2OrigSha}`;
    await localStore.putBuffer(doc2Key, doc2Gz);

    const insArt = db.prepare(`
      INSERT INTO artifacts(
        id, kind, category, domain, entity_id, mount_id, uri, title, summary, mtime, bytes,
        headings_json, parse_status, parse_note, content_sha256, sensitivity,
        blob_key, blob_sha256, blob_encoding, blob_bytes, original_bytes, blob_mime, vault_status, origin_node
      ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
    `);
    insArt.run(
      "art:mac:doc1", "markdown", "repo_doc", "work:acme", "ent:aurora", "mount:docs", "/mac/doc1.md",
      "Mac Doc One", "sum1", 1000, doc1Bytes.length, '["Mac Doc One"]', "ok", "", "c1", "public_work",
      doc1Key, doc1Sha, "identity", doc1Bytes.length, doc1Bytes.length, "text/markdown", "stored", macDeviceId,
    );
    insArt.run(
      "art:mac:doc2", "session_digest", "ai_output", "study:personal", null, "mount:sessions", "/mac/sess.jsonl",
      "Mac Private Session", "sum2", 2000, doc2Raw.length, '["Session"]', "ok", "", "c2", "private_self",
      doc2Key, doc2OrigSha, "gzip", doc2Gz.length, doc2Raw.length, "application/x-ndjson", "stored", macDeviceId,
    );
    // Online row in local DB MUST be filtered out before enqueueing
    insArt.run(
      "art:online:feishu:leak", "feishu_doc", "online_source", "work:acme", null, "online:feishu", "feishu://doc/1",
      "Online Doc", "sum3", 3000, 10, "[]", "ok", "", "c3", "public_work",
      "", "", "identity", 0, 0, "", "none", "vps",
    );
    db.prepare("INSERT INTO chunks(artifact_id, domain, entity_id, ord, heading, raw_text, est_tokens) VALUES (?,?,?,?,?,?,?)").run(
      "art:mac:doc1", "work:acme", "ent:aurora", 0, "Mac Doc One", doc1Bytes.toString("utf8"), 80,
    );
    db.close();
    localStore.close?.();

    // --- Session 1 (OFFLINE / Mac asleep): capture local diff into edge-outbox.sqlite, then CLOSE daemon ---
    let isOnline = false;
    const noopReq: EdgeHubRequest = async () => {
      throw new Error("should not call hub while offline");
    };
    const sync1 = createKbEdgeSync({
      kbCfg: loaded.cfg,
      request: noopReq,
      online: () => isOnline,
      outboxDbPath: outboxPath,
      chunkBytes: 512, // force multi-chunk upload!
    });
    const cap1 = await sync1.captureLocalDiff();
    assert.equal(cap1.upserts, 2, "Only the 2 non-online docs should be captured");
    assert.equal(cap1.enqueuedBatches, 2, "batchSize=1 produces 2 strict FIFO batches");
    assert.equal(sync1.pendingCount(), 2);
    sync1.close();

    // --- Session 2 (AFTER RESTART): open brand-new KbEdgeSync against the SAME edge-outbox.sqlite ---
    let fakeNow = 1_760_000_000_000;
    const uploadedChunks = new Map<string, Buffer[]>();
    const uploadedBlobs = new Map<string, Buffer>();
    const pushedOrder: string[] = [];
    const pushedBatchIds: string[] = [];
    let fail503Remaining = 2; // test exponential backoff 2s -> 10s
    let inject409Once = true; // test 409 missing_blobs re-upload retry with exact same batch_id

    const mockHubRequest: EdgeHubRequest = async (_method, path, body) => {
      if (path === "/node/v1/kb/missing-blobs") {
        if (fail503Remaining > 0) {
          fail503Remaining--;
          return { status: 503, body: { error: "hub busy", code: "kb_busy" } };
        }
        const items = (body as { items: { blob_key: string }[] }).items;
        // Simulate race on first doc: report not missing here so push-delta returns 409 missing_blobs!
        if (inject409Once && items.some((i) => i.blob_key === doc1Key)) {
          return { status: 200, body: { missing: [] } };
        }
        const missing = items.map((i) => i.blob_key).filter((k) => !uploadedBlobs.has(k));
        return { status: 200, body: { missing } };
      }

      if (path === "/node/v1/blobs") {
        const b = body as { sha: string; offset: number; data_b64: string; total: number; vault_key: string };
        const parts = uploadedChunks.get(b.vault_key) ?? [];
        const have = parts.reduce((s, p) => s + p.length, 0);
        if (b.offset !== have) {
          return { status: 200, body: { done: false, next_offset: have } };
        }
        const piece = Buffer.from(b.data_b64, "base64");
        parts.push(piece);
        uploadedChunks.set(b.vault_key, parts);
        const nextSize = have + piece.length;
        if (nextSize < b.total) {
          return { status: 200, body: { done: false, next_offset: nextSize } };
        }
        const full = Buffer.concat(parts);
        assert.equal(sha256Hex(full), b.sha);
        uploadedBlobs.set(b.vault_key, full);
        return { status: 200, body: { done: true, next_offset: b.total } };
      }

      if (path === "/node/v1/kb/push-delta") {
        const req = body as { batch_id: string; upserts: { artifact_id: string; blob_key: string }[]; deletes: { artifact_id: string }[] };
        pushedBatchIds.push(req.batch_id);
        const missing = req.upserts.map((u) => u.blob_key).filter((k) => k && !uploadedBlobs.has(k));
        if (missing.length > 0) {
          inject409Once = false;
          return { status: 409, body: { ok: false, code: "missing_blobs", missing_blobs: missing } };
        }
        for (const u of req.upserts) pushedOrder.push(`upsert:${u.artifact_id}`);
        for (const d of req.deletes) pushedOrder.push(`delete:${d.artifact_id}`);
        return {
          status: 200,
          body: { ok: true, duplicate: false, applied: req.upserts.length, deleted: req.deletes.length, skipped_conflicts: [] },
        };
      }

      throw new Error(`Unexpected path: ${path}`);
    };

    isOnline = true;
    const sync2 = createKbEdgeSync({
      kbCfg: loaded.cfg,
      request: mockHubRequest,
      online: () => isOnline,
      outboxDbPath: outboxPath,
      chunkBytes: 512,
      now: () => fakeNow,
    });
    cleanups.push(() => sync2.close());

    assert.equal(sync2.pendingCount(), 2, "Persisted outbox batches MUST survive restart");

    // Attempt 1 hits 503 -> backoff 2s (EDGE_SYNC_BACKOFF_MS[0]), strict FIFO halts before batch 2
    const d1 = await sync2.drainOnce();
    assert.equal(d1.acked, 0);
    assert.equal(d1.failed, 1);
    assert.equal(d1.pending, 2);

    // Before 2s elapses -> drainOnce respects next_retry_at and makes 0 calls
    fakeNow += 1000;
    const dEarly = await sync2.drainOnce();
    assert.equal(dEarly.acked, 0);
    assert.equal(dEarly.failed, 0);

    // At +2s -> Attempt 2 hits second 503 -> backoff 10s (EDGE_SYNC_BACKOFF_MS[1])
    fakeNow += EDGE_SYNC_BACKOFF_MS[0];
    const d2 = await sync2.drainOnce();
    assert.equal(d2.failed, 1);

    // At +10s -> drains both batches FIFO! Batch 1 hits 409 missing_blobs, uploads multi-chunk doc1, retries EXACT SAME batch_id!
    fakeNow += EDGE_SYNC_BACKOFF_MS[1];
    const d3 = await sync2.drainOnce();
    assert.equal(d3.acked, 2);
    assert.equal(d3.failed, 0);
    assert.equal(d3.pending, 0);
    assert.deepEqual(pushedOrder, ["upsert:art:mac:doc1", "upsert:art:mac:doc2"]);
    // Verify batch 1 was retried with exact same batch_id after 409 missing_blobs
    assert.equal(pushedBatchIds.length, 3);
    assert.equal(pushedBatchIds[0], pushedBatchIds[1], "409 retry MUST reuse exact same batch_id");
    assert.deepEqual(uploadedBlobs.get(doc1Key), doc1Bytes);
    assert.deepEqual(uploadedBlobs.get(doc2Key), doc2Gz);

    // Delete doc1 locally -> captureLocalDiff enqueues delete and drains it cleanly
    const db2 = openDb(dbPath);
    db2.prepare("DELETE FROM artifacts WHERE id = 'art:mac:doc1'").run();
    db2.close();

    const capDel = await sync2.captureLocalDiff();
    assert.equal(capDel.deletes, 1);
    const dDel = await sync2.drainOnce();
    assert.equal(dDel.acked, 1);
    assert.equal(dDel.pending, 0);
    assert.deepEqual(pushedOrder, ["upsert:art:mac:doc1", "upsert:art:mac:doc2", "delete:art:mac:doc1"]);
  });

  it("keeps a dead-lettered capture dirty and resyncs after the missing blob is restored", async () => {
    const root = mkdtempSync(join(tmpdir(), "ut-edge-dead-letter-recovery-"));
    cleanups.push(() => rmSync(root, { recursive: true, force: true }));
    const dbPath = join(root, "kb.sqlite");
    const outboxPath = join(root, "edge-outbox.sqlite");
    const sourcePath = join(root, "recovered.md");
    const bytes = Buffer.from("recovered blob after dead letter", "utf8");
    const sha = sha256Hex(bytes);
    const blobKey = `work/${sha.slice(0, 2)}/${sha}`;
    const db = openDb(dbPath);
    db.prepare(`
      INSERT INTO artifacts(
        id, kind, category, domain, entity_id, mount_id, uri, title, summary, mtime, bytes,
        headings_json, parse_status, parse_note, content_sha256, sensitivity,
        blob_key, blob_sha256, blob_encoding, blob_bytes, original_bytes, blob_mime, vault_status, origin_node
      ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
    `).run(
      "art:recoverable", "markdown", "repo_doc", "work:recovery", null, "mount:recovery", sourcePath,
      "Recoverable note", "summary", 1000, bytes.length, "[]", "ok", "", "content", "public_work",
      blobKey, sha, "identity", bytes.length, bytes.length, "text/markdown", "stored", "edge",
    );
    db.close();

    const cfg = {
      dbPath,
      snapshotHtmlPath: join(root, "snap.html"),
      mcpLogPath: join(root, "mcp.jsonl"),
      sessionLookbackDays: 7,
      maxFileBytes: 5_000_000,
      excludePatterns: [],
      repoRoots: [],
      wikiMounts: [],
      agentLogSources: [],
      onlineSources: [],
      vault: { driver: "file" as const, localDir: join(root, "vault") },
      sync: { mode: "edge" as const, nodeId: "e".repeat(64), outboxDbPath: outboxPath },
    };

    let pushed = 0;
    const req: EdgeHubRequest = async (_method, path, body) => {
      if (path === "/node/v1/kb/missing-blobs") {
        return { status: 200, body: { missing: [(body as { items: { blob_key: string }[] }).items[0]!.blob_key] } };
      }
      if (path === "/node/v1/blobs") {
        const b = body as { sha: string; data_b64: string; total: number };
        assert.equal(sha256Hex(Buffer.from(b.data_b64, "base64")), b.sha);
        return { status: 200, body: { done: true, next_offset: b.total } };
      }
      if (path === "/node/v1/kb/push-delta") {
        pushed++;
        const payload = body as { upserts: unknown[] };
        assert.equal(payload.upserts.length, 1);
        return { status: 200, body: { ok: true, duplicate: false, applied: 1, deleted: 0, skipped_conflicts: [] } };
      }
      throw new Error(`Unexpected path: ${path}`);
    };

    const sync = createKbEdgeSync({ kbCfg: cfg, request: req, online: () => true, outboxDbPath: outboxPath });
    cleanups.push(() => sync.close());
    const first = await sync.captureLocalDiff();
    assert.equal(first.enqueuedBatches, 1);
    const failed = await sync.drainOnce();
    assert.equal(failed.deadLettered, 1, "missing local blob must enter dead letter");
    assert.equal(sync.pendingCount(), 0);

    // The artifact metadata and hash are unchanged; only the source blob is restored.
    writeFileSync(sourcePath, bytes);
    const second = await sync.captureLocalDiff();
    assert.equal(second.enqueuedBatches, 1, "dead-lettered state must remain dirty and requeue");
    const recovered = await sync.drainOnce();
    assert.equal(recovered.acked, 1);
    assert.equal(pushed, 1);
    assert.equal(sync.pendingCount(), 0);
  });

  it("createNodeKb commitBlob & applyDelta enforce validation, 409 missing_blobs, and migration CLI --dry-run runs cleanly", async () => {
    const root = mkdtempSync(join(tmpdir(), "ut-node-kb-w3-"));
    cleanups.push(() => rmSync(root, { recursive: true, force: true }));
    const cfgPath = join(root, "kb.json");
    const dbPath = join(root, "kb.sqlite");
    writeFileSync(
      cfgPath,
      JSON.stringify({
        dbPath,
        snapshotHtmlPath: join(root, "snap.html"),
        mcpLogPath: join(root, "mcp.jsonl"),
        sessionLookbackDays: 7,
        maxFileBytes: 1_000_000,
        excludePatterns: [],
        repoRoots: [],
        wikiMounts: [],
        agentLogSources: [],
        onlineSources: [{ id: "feishu", name: "Feishu", script: "scripts/fake.ts", enabled: true }],
        vault: { driver: "file", localDir: join(root, "vault") },
      }),
      "utf8",
    );
    const db = openDb(dbPath);
    db.close();

    const nodeKb = createNodeKb({ configPath: cfgPath, watch: false, kbIncomingDir: join(root, "kb-incoming") });
    cleanups.push(() => nodeKb.close());

    // Invalid staging_id fails Zod with 400 invalid_request
    const badCommit = await nodeKb.commitBlob({
      staging_id: "../escape",
      vault_key: `work/aa/${"a".repeat(64)}`,
      transfer_sha256: "a".repeat(64),
      original_sha256: "a".repeat(64),
      payload_bytes: 5,
      payload_encoding: "identity",
    });
    assert.equal(badCommit.status, 400);
    assert.equal((badCommit.body as { code?: string }).code, "invalid_request");

    // Missing blob in applyDelta returns 409 missing_blobs without writing batch_id
    const missingSha = "f".repeat(64);
    const missingKey = `work/ff/${missingSha}`;
    const batchId = randomUUID();
    const res409 = await nodeKb.applyDelta({
      batch_id: batchId,
      origin_node: "a".repeat(64),
      upserts: [
        makeDeltaItem({
          artifact_id: "art:mac:missing",
          blob_key: missingKey,
          blob_sha256: missingSha,
          original_bytes: 10,
          payload_bytes: 10,
        }),
      ],
      deletes: [],
    });
    assert.equal(res409.status, 409);
    assert.equal((res409.body as { code?: string }).code, "missing_blobs");
    assert.deepEqual((res409.body as { missing_blobs?: string[] }).missing_blobs, [missingKey]);

    // Migration CLI --dry-run succeeds with zero hardcoded hosts/secrets and produces edge + authority configs
    const macDevId = "1".repeat(64);
    const { stdout } = await execFileAsync(process.execPath, [
      MIGRATE_SCRIPT_PATH,
      "--ssh",
      "ut@vps-host",
      "--vps-home",
      "/srv/data/ut-hub",
      "--s3-bucket",
      "untread-kb",
      "--mac-device-id",
      macDevId,
      "--mac-kb-config",
      cfgPath,
      "--dry-run",
    ]);
    const plan = JSON.parse(stdout) as {
      dry_run: boolean;
      mac_edge_sync: { mode: string; nodeId: string };
      mac_edge_online_sources: unknown[];
      vps_authority_sync: { mode: string; nodeId: string };
      vps_authority_vault: { driver: string; s3: { endpoint: string; bucket: string } };
    };
    assert.equal(plan.dry_run, true);
    assert.deepEqual(plan.mac_edge_sync, { mode: "edge", nodeId: macDevId });
    assert.deepEqual(plan.mac_edge_online_sources, []);
    assert.deepEqual(plan.vps_authority_sync, { mode: "authority", nodeId: "vps" });
    assert.equal(plan.vps_authority_vault.driver, "s3");
    assert.equal(plan.vps_authority_vault.s3.endpoint, "http://127.0.0.1:9000");
    assert.equal(plan.vps_authority_vault.s3.bucket, "untread-kb");
  });

  it("dead-letters unrecoverable local/size/changed-blob errors without wedging FIFO outbox and skips already-UTEV1 local blobs", async () => {
    const root = mkdtempSync(join(tmpdir(), "ut-edge-hol-"));
    cleanups.push(() => rmSync(root, { recursive: true, force: true }));
    const dbPath = join(root, "kb.sqlite");
    const vaultDir = join(root, "vault");
    const outboxPath = join(root, "edge-outbox.sqlite");
    mkdirSync(vaultDir, { recursive: true });
    const db = openDb(dbPath);
    db.close();

    const kbCfg = {
      dbPath,
      snapshotHtmlPath: join(root, "snap.html"),
      mcpLogPath: join(root, "mcp.jsonl"),
      sessionLookbackDays: 7,
      maxFileBytes: 5_000_000,
      excludePatterns: [],
      repoRoots: [],
      wikiMounts: [],
      agentLogSources: [],
      onlineSources: [],
      vault: { driver: "file" as const, localDir: vaultDir },
      sync: { mode: "edge" as const, nodeId: "e".repeat(64), outboxDbPath: outboxPath },
    };

    // 1. resolveLocalBlobFile MUST refuse already-UTEV1-encrypted local vault files (never double-encrypt on VPS!)
    const kek = randomBytes(32);
    const plain = Buffer.from("Personal secret plaintext", "utf8");
    const plainSha = sha256Hex(plain);
    const persKey = `personal/${plainSha.slice(0, 2)}/${plainSha}`;
    const plainUri = join(root, "personal-note.md");
    writeFileSync(plainUri, plain);
    const localVaultStore = createBlobStore({ driver: "file", localDir: vaultDir });
    const encTmp = join(root, "local-enc.bin");
    await encryptFileToUtev1(plainUri, encTmp, {
      blobKey: persKey,
      kek,
      flags: UTEV1_FLAG_RAW,
      payloadBytes: plain.length,
    });
    await localVaultStore.putFile(persKey, encTmp);
    localVaultStore.close?.();

    // Even if blob_encoding wrongly says "identity", UTEV1 magic in vault file must prevent returning vaultPath
    const resolvedWithFallback = resolveLocalBlobFile(
      { blob_key: persKey, blob_encoding: "identity", uri: plainUri, vault_status: "stored" },
      vaultDir,
    );
    assert.deepEqual(resolvedWithFallback, { localPath: plainUri, payloadEncoding: "identity" });

    // Without plaintext uri fallback (or for gzip+aes256gcm), resolveLocalBlobFile MUST return null
    assert.equal(
      resolveLocalBlobFile(
        { blob_key: persKey, blob_encoding: "aes256gcm", uri: join(root, "missing.md"), vault_status: "stored" },
        vaultDir,
      ),
      null,
    );
    assert.equal(
      resolveLocalBlobFile(
        { blob_key: persKey, blob_encoding: "gzip+aes256gcm", uri: plainUri, vault_status: "stored" },
        vaultDir,
      ),
      null,
    );

    // 2. FIFO HOL deadlock regression: deleted (404), truncated (422), oversized (413), and edited-on-disk (422 sha_mismatch -> local_blob_changed)
    const deletedPath = join(root, "deleted.md");
    const delSha = sha256Hex(Buffer.from("gone", "utf8"));
    const delKey = `work/${delSha.slice(0, 2)}/${delSha}`;

    const truncPath = join(root, "truncated.md");
    writeFileSync(truncPath, "short"); // actual 5 bytes, recorded payload_bytes = 50
    const truncSha = sha256Hex(Buffer.from("x".repeat(50), "utf8"));
    const truncKey = `work/${truncSha.slice(0, 2)}/${truncSha}`;

    const bigPath = join(root, "oversized.md");
    const bigBuf = Buffer.from("too-big-for-hub", "utf8");
    writeFileSync(bigPath, bigBuf);
    const bigSha = sha256Hex(bigBuf);
    const bigKey = `work/${bigSha.slice(0, 2)}/${bigSha}`;

    // Fallback art.uri file edited on disk BEFORE drain (v1 queued, then file overwritten with v2 and v2 queued behind v1)
    const editedPath = join(root, "live-doc.md");
    const v1Buf = Buffer.from("version-one-content-1234", "utf8");
    const v1Sha = sha256Hex(v1Buf);
    const v1Key = `work/${v1Sha.slice(0, 2)}/${v1Sha}`;
    const v2Buf = Buffer.from("version-two-content-5678", "utf8"); // same length -> Hub rejects v1 with 422 sha_mismatch
    const v2Sha = sha256Hex(v2Buf);
    const v2Key = `work/${v2Sha.slice(0, 2)}/${v2Sha}`;
    writeFileSync(editedPath, v2Buf);

    // Persistent 422 even when local file STILL matches transfer_sha256 -> dead-lettered after EDGE_SYNC_MAX_422_RETRIES
    const stickyPath = join(root, "sticky422.md");
    const stickyBuf = Buffer.from("unchanged-file-but-hub-422", "utf8");
    writeFileSync(stickyPath, stickyBuf);
    const stickySha = sha256Hex(stickyBuf);
    const stickyKey = `work/${stickySha.slice(0, 2)}/${stickySha}`;

    const tailGoodPath = join(root, "tail-good.md");
    const tailGoodBuf = Buffer.from("final-healthy-batch", "utf8");
    writeFileSync(tailGoodPath, tailGoodBuf);
    const tailGoodSha = sha256Hex(tailGoodBuf);
    const tailGoodKey = `work/${tailGoodSha.slice(0, 2)}/${tailGoodSha}`;

    const ackedBatches: string[] = [];
    let fakeNow = 10_000;

    const mockReq: EdgeHubRequest = async (_method, path, body) => {
      if (path === "/node/v1/kb/missing-blobs") {
        const req = body as { items: { blob_key: string }[] };
        return { status: 200, body: { missing: req.items.map((i) => i.blob_key) } };
      }
      if (path === "/node/v1/blobs") {
        const b = body as { sha: string; data_b64: string; total: number; vault_key: string };
        if (b.vault_key === bigKey) {
          return { status: 413, body: { error: "vault blob too large", code: "payload_too_large" } };
        }
        if (b.vault_key === stickyKey) {
          return { status: 422, body: { error: "sha mismatch", code: "sha_mismatch" } };
        }
        const gotSha = sha256Hex(Buffer.from(b.data_b64, "base64"));
        if (gotSha !== b.sha) {
          return { status: 422, body: { error: "sha mismatch", code: "sha_mismatch" } };
        }
        return { status: 200, body: { done: true, next_offset: b.total } };
      }
      if (path === "/node/v1/kb/push-delta") {
        const req = body as { batch_id: string; upserts: DeltaUpsertItem[] };
        ackedBatches.push(req.batch_id);
        return { status: 200, body: { ok: true, duplicate: false, applied: req.upserts.length, deleted: 0, skipped_conflicts: [] } };
      }
      return { status: 404, body: { error: "not found" } };
    };

    const sync = createKbEdgeSync({
      kbCfg,
      request: mockReq,
      online: () => true,
      now: () => fakeNow,
      backoffMs: [100, 200, 300],
      log: () => {},
    });
    cleanups.push(() => sync.close());

    const bDel = randomUUID();
    const bTrunc = randomUUID();
    const bBig = randomUUID();
    const bEditedV1 = randomUUID();
    const bEditedV2 = randomUUID();
    const bSticky = randomUUID();
    const bTail = randomUUID();

    sync.enqueueBatch(
      { batch_id: bDel, upserts: [makeDeltaItem({ artifact_id: "art:1", blob_key: delKey, blob_sha256: delSha, original_bytes: 4, payload_bytes: 4 })], deletes: [] },
      { [delKey]: { blob_key: delKey, local_path: deletedPath, transfer_sha256: delSha, original_sha256: delSha, payload_bytes: 4, payload_encoding: "identity" } },
    );
    sync.enqueueBatch(
      { batch_id: bTrunc, upserts: [makeDeltaItem({ artifact_id: "art:2", blob_key: truncKey, blob_sha256: truncSha, original_bytes: 50, payload_bytes: 50 })], deletes: [] },
      { [truncKey]: { blob_key: truncKey, local_path: truncPath, transfer_sha256: truncSha, original_sha256: truncSha, payload_bytes: 50, payload_encoding: "identity" } },
    );
    sync.enqueueBatch(
      { batch_id: bBig, upserts: [makeDeltaItem({ artifact_id: "art:3", blob_key: bigKey, blob_sha256: bigSha, original_bytes: bigBuf.length, payload_bytes: bigBuf.length })], deletes: [] },
      { [bigKey]: { blob_key: bigKey, local_path: bigPath, transfer_sha256: bigSha, original_sha256: bigSha, payload_bytes: bigBuf.length, payload_encoding: "identity" } },
    );
    sync.enqueueBatch(
      { batch_id: bEditedV1, upserts: [makeDeltaItem({ artifact_id: "art:4", uri: editedPath, blob_key: v1Key, blob_sha256: v1Sha, original_bytes: v1Buf.length, payload_bytes: v1Buf.length })], deletes: [] },
      { [v1Key]: { blob_key: v1Key, local_path: editedPath, transfer_sha256: v1Sha, original_sha256: v1Sha, payload_bytes: v1Buf.length, payload_encoding: "identity" } },
    );
    sync.enqueueBatch(
      { batch_id: bEditedV2, upserts: [makeDeltaItem({ artifact_id: "art:4", uri: editedPath, blob_key: v2Key, blob_sha256: v2Sha, original_bytes: v2Buf.length, payload_bytes: v2Buf.length })], deletes: [] },
      { [v2Key]: { blob_key: v2Key, local_path: editedPath, transfer_sha256: v2Sha, original_sha256: v2Sha, payload_bytes: v2Buf.length, payload_encoding: "identity" } },
    );
    sync.enqueueBatch(
      { batch_id: bSticky, upserts: [makeDeltaItem({ artifact_id: "art:5", blob_key: stickyKey, blob_sha256: stickySha, original_bytes: stickyBuf.length, payload_bytes: stickyBuf.length })], deletes: [] },
      { [stickyKey]: { blob_key: stickyKey, local_path: stickyPath, transfer_sha256: stickySha, original_sha256: stickySha, payload_bytes: stickyBuf.length, payload_encoding: "identity" } },
    );
    sync.enqueueBatch(
      { batch_id: bTail, upserts: [makeDeltaItem({ artifact_id: "art:6", blob_key: tailGoodKey, blob_sha256: tailGoodSha, original_bytes: tailGoodBuf.length, payload_bytes: tailGoodBuf.length })], deletes: [] },
      { [tailGoodKey]: { blob_key: tailGoodKey, local_path: tailGoodPath, transfer_sha256: tailGoodSha, original_sha256: tailGoodSha, payload_bytes: tailGoodBuf.length, payload_encoding: "identity" } },
    );

    // First pass: dead-letters bDel, bTrunc, bBig, bEditedV1 immediately, acks bEditedV2, then schedules retry 1 for bSticky!
    const d1 = await sync.drainOnce();
    assert.equal(d1.deadLettered, 4, "4 immediately unrecoverable batches must be dead-lettered without wedging FIFO");
    assert.equal(d1.acked, 1, "bEditedV2 behind bEditedV1 must drain immediately in same pass");
    assert.deepEqual(ackedBatches, [bEditedV2]);
    assert.equal(d1.failed, 1);

    // Retry bSticky until EDGE_SYNC_MAX_422_RETRIES exhausts -> dead-letters bSticky and drains bTail cleanly!
    for (let attempt = 2; attempt <= EDGE_SYNC_MAX_422_RETRIES; attempt++) {
      fakeNow += 500;
      await sync.drainOnce();
    }
    assert.equal(sync.pendingCount(), 0);
    assert.equal(sync.deadLetterCount(), 5);
    assert.deepEqual(ackedBatches, [bEditedV2, bTail]);
  });

  it("verifyDeltaBlobsBeforeTx & commitStagedBlob reject blob_key/blob_sha256 mismatch and pre-encrypted UTEV1, and drainVaultOnce triggers onLocalSync on upload", async () => {
    const root = mkdtempSync(join(tmpdir(), "ut-node-w3-guards-"));
    cleanups.push(() => rmSync(root, { recursive: true, force: true }));
    const vaultDir = join(root, "vault");
    const incomingDir = join(root, "kb-incoming");
    mkdirSync(incomingDir, { recursive: true });
    const store = createBlobStore({ driver: "file", localDir: vaultDir });
    cleanups.push(() => store.close?.());

    const goodSha = "a".repeat(64);
    const wrongSha = "b".repeat(64);
    const goodKey = `work/aa/${goodSha}`;

    // Empty blob_sha256 with non-empty blob_key -> 400 invalid_request
    await assert.rejects(
      () =>
        verifyDeltaBlobsBeforeTx(
          [makeDeltaItem({ artifact_id: "art:bad:empty", blob_key: goodKey, blob_sha256: "" })],
          store,
        ),
      (err: unknown) => err instanceof ApplyDeltaError && err.status === 400 && err.code === "invalid_request",
    );

    // Mismatched blob_sha256 with non-empty blob_key -> 400 invalid_request
    await assert.rejects(
      () =>
        verifyDeltaBlobsBeforeTx(
          [makeDeltaItem({ artifact_id: "art:bad:mismatch", blob_key: goodKey, blob_sha256: wrongSha })],
          store,
        ),
      (err: unknown) => err instanceof ApplyDeltaError && err.status === 400 && err.code === "invalid_request",
    );

    // commitStagedBlob rejects pre-encrypted UTEV1 file for personal/*
    const kek = randomBytes(32);
    const kekB64 = kek.toString("base64");
    const plainBuf = Buffer.from("already encrypted staged upload", "utf8");
    const plainSha = sha256Hex(plainBuf);
    const persKey = `personal/${plainSha.slice(0, 2)}/${plainSha}`;
    const plainTmp = join(root, "plain.txt");
    writeFileSync(plainTmp, plainBuf);
    const encTmp = join(root, "enc.bin");
    await encryptFileToUtev1(plainTmp, encTmp, {
      blobKey: persKey,
      kek,
      flags: UTEV1_FLAG_RAW,
      payloadBytes: plainBuf.length,
    });
    const encBuf = readFileSync(encTmp);
    const encSha = sha256Hex(encBuf);
    const stgId = `abcdef012345-${encSha}`;
    writeFileSync(join(incomingDir, `.tmp-${stgId}`), encBuf);
    await assert.rejects(
      () =>
        commitStagedBlob({
          staging_id: stgId,
          vault_key: persKey,
          transfer_sha256: encSha,
          original_sha256: plainSha,
          payload_bytes: encBuf.length,
          payload_encoding: "gzip",
          stagingDir: incomingDir,
          blobStore: store,
          getSecret: (k) => (k === "UT_VAULT_PERSONAL_KEY" ? kekB64 : undefined),
        }),
      (err: unknown) => err instanceof CommitBlobError && err.status === 400 && err.code === "invalid_request",
    );

    // node/src/kb.ts drainVaultOnce triggers onLocalSync iff uploaded > 0
    const cfgPath = join(root, "kb.json");
    const dbPath = join(root, "kb.sqlite");
    writeFileSync(
      cfgPath,
      JSON.stringify({
        dbPath,
        snapshotHtmlPath: join(root, "snap.html"),
        mcpLogPath: join(root, "mcp.jsonl"),
        sessionLookbackDays: 7,
        maxFileBytes: 1_000_000,
        excludePatterns: [],
        repoRoots: [],
        wikiMounts: [],
        agentLogSources: [],
        vault: { driver: "file", localDir: vaultDir },
      }),
      "utf8",
    );
    openDb(dbPath).close();

    let syncTriggers = 0;
    let fakeUploaded = 0;
    const nodeKb = createNodeKb({
      configPath: cfgPath,
      watch: false,
      onLocalSync: () => {
        syncTriggers++;
      },
      writeOps: {
        drainVaultUploadQueue: async () => ({
          processed: fakeUploaded,
          uploaded: fakeUploaded,
          retried: 0,
          failed: 0,
          droppedStale: 0,
        }),
      },
    });
    cleanups.push(() => nodeKb.close());

    fakeUploaded = 0;
    await nodeKb.drainVaultOnce();
    assert.equal(syncTriggers, 0, "drainVaultOnce with uploaded=0 must not trigger onLocalSync");

    fakeUploaded = 2;
    await nodeKb.drainVaultOnce();
    assert.equal(syncTriggers, 1, "drainVaultOnce with uploaded>0 must trigger onLocalSync");
  });
});
