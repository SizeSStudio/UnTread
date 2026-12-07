// Unit tests for scripts/migrate-kb-to-vps.ts (Step 2 resumable Vault backfill + Step 3 SQLite reconciliation + CLI guards).
import assert from "node:assert/strict";
import { createHash, randomBytes } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, it } from "node:test";
import { openDb } from "../../kb/src/index.ts";
import { encryptFileToUtev1, UTEV1_FLAG_RAW } from "../../kb/src/vault/envelope.ts";
import { createBlobStore } from "../../kb/src/vault/store.ts";
import { expectedUtev1Size } from "../../kb/src/vault/types.ts";
import {
  backfillVaultToS3,
  buildAuthorityVpsKbConfig,
  buildEdgeMacKbConfig,
  parseLsofWritablePids,
  parseMigrateArgs,
  reconcileMigratedKbDb,
} from "../migrate-kb-to-vps.ts";

const cleanups: (() => void)[] = [];
afterEach(() => {
  for (const fn of cleanups.splice(0).reverse()) fn();
});

function sha256Hex(buf: Buffer): string {
  return createHash("sha256").update(buf).digest("hex");
}

describe("scripts/migrate-kb-to-vps.ts", () => {
  it("validates CLI flags strictly and rejects unsafe ssh targets or malformed device ids", () => {
    const devId = "a".repeat(64);
    const ok = parseMigrateArgs([
      "--ssh",
      "ut@vps-node",
      "--vps-home",
      "/srv/data/ut-hub",
      "--s3-bucket",
      "untread-kb",
      "--mac-device-id",
      devId,
      "--dry-run",
    ]);
    assert.equal(ok.ssh, "ut@vps-node");
    assert.equal(ok.macDeviceId, devId);
    assert.equal(ok.dryRun, true);

    assert.throws(() =>
      parseMigrateArgs(["--ssh", "ut@host;rm -rf /", "--mac-device-id", devId]),
    );
    assert.throws(() =>
      parseMigrateArgs(["--ssh", "ut@host", "--mac-device-id", "not-64-hex"]),
    );
    assert.throws(() =>
      parseMigrateArgs(["--ssh", "ut@host", "--vps-home", "/srv/../etc", "--mac-device-id", devId]),
    );
  });

  it("backfills Vault with UTEV1 encryption for personal/*, resumes from checkpoint, and reconciles origin_node & blob_encoding", async () => {
    const root = mkdtempSync(join(tmpdir(), "ut-mig-test-"));
    cleanups.push(() => rmSync(root, { recursive: true, force: true }));

    const macDbPath = join(root, "mac.sqlite");
    const macVaultDir = join(root, "mac-vault");
    const targetVaultDir = join(root, "vps-s3-sim");
    const checkpointPath = join(root, "manifest.json");
    const spoolDir = join(root, "spool");
    const kek = randomBytes(32);
    const kekB64 = kek.toString("base64");
    const macDeviceId = "9".repeat(64);

    // Seed Mac local FileBlobStore (unencrypted personal/* + work/*) and Mac kb.sqlite
    const macStore = createBlobStore({ driver: "file", localDir: macVaultDir });
    const workBuf = Buffer.from("# Work Spec\n", "utf8");
    const workSha = sha256Hex(workBuf);
    const workKey = `work/${workSha.slice(0, 2)}/${workSha}`;
    await macStore.putBuffer(workKey, workBuf);

    const persBuf = Buffer.from("Private Mac reflection", "utf8");
    const persSha = sha256Hex(persBuf);
    const persKey = `personal/${persSha.slice(0, 2)}/${persSha}`;
    await macStore.putBuffer(persKey, persBuf);
    macStore.close?.();

    const db = openDb(macDbPath);
    const ins = db.prepare(`
      INSERT INTO artifacts(
        id, kind, category, domain, entity_id, mount_id, uri, title, summary, mtime, bytes,
        sensitivity, blob_key, blob_sha256, blob_encoding, blob_bytes, original_bytes, vault_status, origin_node
      ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
    `);
    ins.run(
      "art:local:work1", "markdown", "repo_doc", "work:acme", null, "mount:docs", "/mac/work.md",
      "Work Spec", "", 1000, workBuf.length, "public_work", workKey, workSha, "identity", workBuf.length, workBuf.length, "stored", "local",
    );
    ins.run(
      "art:local:pers1", "markdown", "wiki_note", "study:personal", null, "mount:priv", "/mac/priv.md",
      "Private Note", "", 2000, persBuf.length, "private_self", persKey, persSha, "identity", persBuf.length, persBuf.length, "stored", "local",
    );
    ins.run(
      "art:online:feishu:1", "feishu_doc", "online_source", "work:acme", null, "online:feishu", "feishu://doc/1",
      "Feishu Online", "", 3000, 10, "public_work", "", "", "identity", 0, 0, "none", "local",
    );
    db.prepare(`
      INSERT INTO artifact_versions(artifact_id, version_no, blob_key, blob_sha256, blob_encoding, blob_bytes, original_bytes, mtime, title, created_at)
      VALUES ('art:local:pers1', 1, ?, ?, 'identity', ?, ?, 2000, 'Private Note', '2026-12-07T00:00:00Z')
    `).run(persKey, persSha, persBuf.length, persBuf.length);
    db.close();

    // Run Step 2 backfill into simulated target VPS Vault store
    const targetStore = createBlobStore(
      { driver: "file", localDir: targetVaultDir, spoolDir },
      { getSecret: (k) => (k === "UT_VAULT_PERSONAL_KEY" ? kekB64 : undefined) },
    );
    cleanups.push(() => targetStore.close?.());

    const bf1 = await backfillVaultToS3({
      macDbPath,
      macVaultLocalDir: macVaultDir,
      s3Store: targetStore,
      s3Bucket: "untread-kb",
      personalKek: kek,
      checkpointPath,
      spoolDir,
      log: () => {},
    });
    assert.equal(bf1.totalBlobs, 2);
    assert.equal(bf1.uploaded, 2);
    assert.equal(bf1.resumed, 0);

    // Target personal/* blob MUST be UTEV1-encrypted and decrypt byte-exact
    const rawTargetPersonal = readFileSync(join(targetVaultDir, persKey));
    assert.equal(rawTargetPersonal.subarray(0, 6).toString("ascii"), "UTEV1\0");
    assert.equal(rawTargetPersonal.length, expectedUtev1Size(persBuf.length));
    const dec = await targetStore.getRange(persKey, 0, persBuf.length, { decrypt: true });
    assert.deepEqual(dec.data, persBuf);

    // Re-running Step 2 resumes 100% from checkpoint manifest (0 re-uploads!)
    const bf2 = await backfillVaultToS3({
      macDbPath,
      macVaultLocalDir: macVaultDir,
      s3Store: targetStore,
      s3Bucket: "untread-kb",
      personalKek: kek,
      checkpointPath,
      spoolDir,
      log: () => {},
    });
    assert.equal(bf2.uploaded, 0);
    assert.equal(bf2.resumed, 2);

    // Run Step 3 reconciliation on kb.sqlite
    const reconDb = openDb(macDbPath);
    try {
      const rec = reconcileMigratedKbDb(reconDb, bf2.manifest, macDeviceId);
      assert.equal(rec.quickCheck, "ok");
      assert.equal(rec.onlineAssignedVps, 1);
      assert.equal(rec.localAssignedMac, 2);

      const persRow = reconDb
        .prepare("SELECT origin_node, blob_encoding, blob_bytes FROM artifacts WHERE id = 'art:local:pers1'")
        .get() as { origin_node: string; blob_encoding: string; blob_bytes: number };
      assert.equal(persRow.origin_node, macDeviceId);
      assert.equal(persRow.blob_encoding, "aes256gcm");
      assert.equal(persRow.blob_bytes, expectedUtev1Size(persBuf.length));

      const persVer = reconDb
        .prepare("SELECT blob_encoding, blob_bytes FROM artifact_versions WHERE artifact_id = 'art:local:pers1'")
        .get() as { blob_encoding: string; blob_bytes: number };
      assert.equal(persVer.blob_encoding, "aes256gcm");
      assert.equal(persVer.blob_bytes, expectedUtev1Size(persBuf.length));

      const onlineRow = reconDb
        .prepare("SELECT origin_node FROM artifacts WHERE id = 'art:online:feishu:1'")
        .get() as { origin_node: string };
      assert.equal(onlineRow.origin_node, "vps");
    } finally {
      reconDb.close();
    }

    // Verify Step 4 config builders
    const edgeCfg = buildEdgeMacKbConfig({ onlineSources: [{ id: "feishu", enabled: true }] }, macDeviceId);
    assert.deepEqual(edgeCfg.onlineSources, []);
    assert.deepEqual(edgeCfg.sync, { mode: "edge", nodeId: macDeviceId });

    const vpsCfg = buildAuthorityVpsKbConfig(
      {
        onlineSources: [{ id: "feishu", enabled: true }],
        agentLogSources: [{ kind: "claude", path: "/Users/example/.claude/projects" }],
        repoRoots: [{ path: "/Users/example/repos", domain: "work:acme", org: "acme" }],
        watchDirs: ["/Users/example/docs"],
      },
      { vpsHome: "/srv/data/ut-hub", s3Bucket: "untread-kb" },
    );
    assert.deepEqual(vpsCfg.sync, { mode: "authority", nodeId: "vps" });
    assert.deepEqual(vpsCfg.agentLogSources, []);
    assert.deepEqual(vpsCfg.repoRoots, []);
    assert.deepEqual(vpsCfg.watchDirs, []);
    assert.equal((vpsCfg.vault as { driver: string }).driver, "s3");
  });

  it("parseLsofWritablePids parses lsof -F pfca access modes (aw/au), skips readers (ar) and selfPid", () => {
    const sample = [
      "p101",
      "cnode",
      "f3",
      "ar",
      "p202",
      "cnode",
      "f4",
      "au",
      "f5",
      "aw",
      "p303",
      "csqlite3",
      "f6",
      "aw",
      "p404",
      "cself",
      "f7",
      "au",
      "p505",
      "cviewer",
      "f8",
      "a ",
    ].join("\n");
    assert.deepEqual(parseLsofWritablePids(sample, 404), ["202", "303"]);
    assert.deepEqual(parseLsofWritablePids("p101\ncnode\nf3\nar\n", 999), []);
  });

  it("backfillVaultToS3 uploads already-UTEV1 personal/* blobs as-is without double-encrypting and rejects corrupt metadata", async () => {
    const root = mkdtempSync(join(tmpdir(), "ut-mig-utev1-"));
    cleanups.push(() => rmSync(root, { recursive: true, force: true }));

    const macDbPath = join(root, "mac.sqlite");
    const macVaultDir = join(root, "mac-vault");
    const targetVaultDir = join(root, "vps-s3-sim");
    const checkpointPath = join(root, "manifest.json");
    const spoolDir = join(root, "spool");
    const kek = randomBytes(32);
    const kekB64 = kek.toString("base64");

    const plainBuf = Buffer.from("Already encrypted personal diary", "utf8");
    const plainSha = sha256Hex(plainBuf);
    const persKey = `personal/${plainSha.slice(0, 2)}/${plainSha}`;

    // Pre-encrypt personal blob into Mac local vault (simulating existing UTEV1 ciphertext on disk)
    const plainTmp = join(root, "plain.txt");
    const encTmp = join(root, "pre-enc.bin");
    const { writeFileSync } = await import("node:fs");
    writeFileSync(plainTmp, plainBuf);
    await encryptFileToUtev1(plainTmp, encTmp, {
      blobKey: persKey,
      kek,
      flags: UTEV1_FLAG_RAW,
      payloadBytes: plainBuf.length,
    });
    const preEncBytes = readFileSync(encTmp);
    const macStore = createBlobStore({ driver: "file", localDir: macVaultDir });
    await macStore.putBuffer(persKey, preEncBytes);
    macStore.close?.();

    const db = openDb(macDbPath);
    db.prepare(`
      INSERT INTO artifacts(
        id, kind, category, domain, entity_id, mount_id, uri, title, summary, mtime, bytes,
        sensitivity, blob_key, blob_sha256, blob_encoding, blob_bytes, original_bytes, vault_status, origin_node
      ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
    `).run(
      "art:local:preenc", "markdown", "wiki_note", "study:personal", null, "mount:priv", "/mac/diary.md",
      "Diary", "", 1000, plainBuf.length, "private_self", persKey, plainSha, "aes256gcm", preEncBytes.length, plainBuf.length, "stored", "local",
    );
    db.close();

    const targetStore = createBlobStore(
      { driver: "file", localDir: targetVaultDir, spoolDir },
      { getSecret: (k) => (k === "UT_VAULT_PERSONAL_KEY" ? kekB64 : undefined) },
    );
    cleanups.push(() => targetStore.close?.());

    const res = await backfillVaultToS3({
      macDbPath,
      macVaultLocalDir: macVaultDir,
      s3Store: targetStore,
      s3Bucket: "untread-kb",
      personalKek: kek,
      checkpointPath,
      spoolDir,
      log: () => {},
    });
    assert.equal(res.uploaded, 1);

    // Must be single-encrypted (exact preEncBytes) and decrypt cleanly in one pass
    const stored = readFileSync(join(targetVaultDir, persKey));
    assert.deepEqual(stored, preEncBytes, "Already-UTEV1 blob must not be double-encrypted");
    const dec = await targetStore.getRange(persKey, 0, plainBuf.length, { decrypt: true });
    assert.deepEqual(dec.data, plainBuf);

    // Contradictory local vault file: blob_encoding=aes256gcm without UTEV1 magic must throw instead of silently re-encrypting
    const badPlain = Buffer.from("Not actually UTEV1", "utf8");
    const badSha = sha256Hex(badPlain);
    const badKey = `personal/${badSha.slice(0, 2)}/${badSha}`;
    const macStore2 = createBlobStore({ driver: "file", localDir: macVaultDir });
    await macStore2.putBuffer(badKey, badPlain);
    macStore2.close?.();

    const db2 = openDb(macDbPath);
    db2.prepare(`
      INSERT INTO artifacts(
        id, kind, category, domain, entity_id, mount_id, uri, title, summary, mtime, bytes,
        sensitivity, blob_key, blob_sha256, blob_encoding, blob_bytes, original_bytes, vault_status, origin_node
      ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
    `).run(
      "art:local:corrupt", "markdown", "wiki_note", "study:personal", null, "mount:priv", "/mac/corrupt.md",
      "Corrupt", "", 2000, badPlain.length, "private_self", badKey, badSha, "aes256gcm", badPlain.length, badPlain.length, "stored", "local",
    );
    db2.close();

    await assert.rejects(
      () =>
        backfillVaultToS3({
          macDbPath,
          macVaultLocalDir: macVaultDir,
          s3Store: targetStore,
          s3Bucket: "untread-kb",
          personalKek: kek,
          checkpointPath,
          spoolDir,
          log: () => {},
        }),
      /lacks UTEV1 magic header/,
    );
  });
});
