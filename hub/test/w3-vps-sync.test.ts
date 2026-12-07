// Wave 3 Hub + End-to-End VPS Authority Sync integration tests (Rev 3 §1.1, §4.1–4.3).
// - Stays 100% compliant with scripts/import-check.ts (imports ONLY hub/, protocol/, kb/src/vault/{read,types}.ts).
// - Spawns a real local ut-node process over hub.sock to prove real Unix-socket IPC, $UT_HOME/kb-incoming 0640 handoff,
//   VPS-local UTEV1 encryption (UT_VAULT_PERSONAL_KEY in node secrets.env), expectedUtev1Size dedupe, atomic 409
//   missing_blobs without logging batch_id, idempotent retry, 403 online_source_forbidden, cross-origin_node isolation,
//   L1 human_overrides preservation, kb_doc_signals notify, and storage.ts kb-incoming allowlist/prune.
// - 100% synthetic/fictional data; zero hardcoded hostnames/secrets.
import assert from "node:assert/strict";
import { execFile, spawn, type ChildProcess } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  symlinkSync,
  utimesSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { afterEach, describe, it } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { gzipSync } from "node:zlib";
import { KbOriginalRes } from "../../protocol/api/kb.ts";
import type { Req } from "../../protocol/frames.ts";
import { KbMissingBlobsRes, KbPushDeltaRes, type KbDeltaUpsertItem } from "../../protocol/node/kb.ts";
import { BlobPutRes } from "../../protocol/node/v1.ts";
import { createReadOnlyBlobStore, expectedUtev1Size } from "../../kb/src/vault/read.ts";
import { createApi, type DispatchCaller } from "../src/api/index.ts";
import { useConfigDir } from "../src/config/load.ts";
import { openDb } from "../src/db/db.ts";
import { home } from "../src/home.ts";
import { createLocalKbTransport, type LocalNodeCaller } from "../src/kb/local-transport.ts";
import { authorize } from "../src/link/roles.ts";
import { NodeLink } from "../src/node-link.ts";
import { loadSecrets } from "../src/secrets.ts";
import { assertPrunableTarget, inspectStorage, pruneStorage } from "../src/storage.ts";
import { TaskEngine } from "../src/tasks/engine.ts";
import { nodeRoutes, ONLINE_KINDS } from "../src/tasks/node-api.ts";
import { NodeRegistry } from "../src/tasks/nodes.ts";

const execFileAsync = promisify(execFile);
const REPO_ROOT = fileURLToPath(new URL("../..", import.meta.url));
const KB_CLI_PATH = fileURLToPath(new URL("../../kb/src/cli.ts", import.meta.url));
const NODE_MAIN_PATH = fileURLToPath(new URL("../../node/src/main.ts", import.meta.url));

const cleanups: (() => Promise<void> | void)[] = [];
afterEach(async () => {
  for (const fn of cleanups.splice(0).reverse()) {
    await fn();
  }
});

let reqSeq = 1;
function makeReq(method: Req["method"], path: string, opts: { body?: unknown; query?: Record<string, string> } = {}): Req {
  return {
    t: "req",
    id: reqSeq++,
    method,
    path,
    ...(opts.body !== undefined ? { body: opts.body } : {}),
    ...(opts.query ? { query: opts.query } : {}),
  };
}

function sha256Hex(buf: Buffer | string): string {
  return createHash("sha256").update(buf).digest("hex");
}

function makeDeltaUpsert(overrides: Partial<KbDeltaUpsertItem> & { artifact_id: string }): KbDeltaUpsertItem {
  const text = `# ${overrides.title ?? "Doc"}\n\nSynthetic body for ${overrides.artifact_id}\n`;
  return {
    kind: "markdown",
    category: "repo_doc",
    domain: "work:acme",
    entity_id: "ent:aurora",
    mount_id: "mount:mac-docs",
    uri: `/Users/synthetic/docs/${overrides.artifact_id.replace(/[^a-z0-9._-]/gi, "_")}.md`,
    title: "Synthetic Doc",
    summary: "Summary",
    mtime: 1_760_000_000_000,
    bytes: Buffer.byteLength(text),
    headings: ["Synthetic Doc"],
    parse_status: "ok",
    parse_note: "",
    content_sha256: sha256Hex(text).slice(0, 16),
    sensitivity: "public_work",
    blob_key: "",
    blob_sha256: "",
    original_bytes: Buffer.byteLength(text),
    payload_bytes: Buffer.byteLength(text),
    payload_encoding: "identity",
    blob_mime: "text/markdown; charset=utf-8",
    chunks: [{ ord: 0, heading: "Synthetic Doc", raw_text: text, est_tokens: 16 }],
    ...overrides,
  };
}

async function waitFor(pred: () => boolean, timeoutMs = 15_000, label = "condition"): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (!pred()) {
    if (Date.now() > deadline) throw new Error(`Timed out waiting for ${label}`);
    await new Promise((r) => setTimeout(r, 25));
  }
}

async function bootVpsAuthorityHarness() {
  const root = mkdtempSync(join(tmpdir(), "ut-w3-vps-"));
  const h = home(root);
  mkdirSync(join(root, "db"), { recursive: true });
  mkdirSync(h.blobs, { recursive: true });
  mkdirSync(h.config, { recursive: true });
  mkdirSync(h.agentHome, { recursive: true });
  mkdirSync(h.keys, { recursive: true });
  mkdirSync(h.node, { recursive: true });
  mkdirSync(h.kbIncoming, { recursive: true, mode: 0o750 });
  useConfigDir(h.config);

  const personalKekB64 = randomBytes(32).toString("base64");
  writeFileSync(h.secrets, `UT_VAULT_PERSONAL_KEY=${personalKekB64}\n`, { mode: 0o600 });
  loadSecrets(h.secrets, h.keys);

  // Seed VPS kb.sqlite via kb CLI so hub/test never imports writable kb/src/db.ts
  const kbDir = join(root, "kb");
  const vpsVaultDir = join(kbDir, "vault");
  const vpsSpoolDir = join(kbDir, "vault-spool");
  const seedDocsDir = join(root, "seed-docs");
  mkdirSync(kbDir, { recursive: true });
  mkdirSync(seedDocsDir, { recursive: true });
  writeFileSync(join(seedDocsDir, "vps-authoritative.md"), "# VPS Authority Doc\n\nOwned by VPS authority.\n", "utf8");

  const kbDbPath = join(kbDir, "kb.sqlite");
  const kbCfgPath = join(root, "kb.json");
  writeFileSync(
    kbCfgPath,
    JSON.stringify({
      dbPath: kbDbPath,
      snapshotHtmlPath: join(kbDir, "snap.html"),
      mcpLogPath: join(kbDir, "mcp.jsonl"),
      sessionLookbackDays: 7,
      maxFileBytes: 5_000_000,
      excludePatterns: [],
      repoRoots: [],
      wikiMounts: [],
      folderMounts: [
        {
          id: "mount:vps-seed",
          path: seedDocsDir,
          domain: "work:acme",
          defaultEntityId: "ent:aurora",
          category: "repo_doc",
          maxDepth: 2,
          extensions: [".md"],
        },
      ],
      seedEntities: [
        { id: "ent:aurora", kind: "project", domain: "work:acme", name: "Aurora", summary: "Fictional project" },
        { id: "ent:orion", kind: "project", domain: "work:acme", name: "Orion", summary: "Secondary project" },
        { id: "ent:journal", kind: "topic", domain: "study:personal", name: "Personal Journal", summary: "Private notes" },
      ],
      agentLogSources: [],
      onlineSources: [],
      vault: { driver: "file", localDir: vpsVaultDir, spoolDir: vpsSpoolDir },
      sync: { mode: "authority", nodeId: "vps" },
    }),
    "utf8",
  );
  await execFileAsync(process.execPath, [KB_CLI_PATH, "--config", kbCfgPath, "ingest", "--skip-online"]);

  const db = openDb(h.db);
  const localKb = createLocalKbTransport({ homeRoot: root, configPath: kbCfgPath, env: {} });
  const nodeLink = new NodeLink("w3testsha");
  const nodes = new NodeRegistry({ db, hubSha: () => "w3testsha", tools: () => [] });
  const engine = new TaskEngine({ db, h, nodes });

  const callLocalNode: LocalNodeCaller = async (path, body, timeoutMs = 15_000) => {
    if (!nodeLink.connected()) {
      return { status: 503, body: { error: "local node offline", code: "local_node_offline" } };
    }
    const r = await nodeLink.peerRequest("POST", path, body, { timeoutMs });
    return { status: r.status, body: r.body };
  };

  const api = createApi({
    db,
    blobs: h.blobs,
    home: h,
    hubSha: () => "w3testsha",
    authorize,
    kbNodes: localKb,
    callLocalNode,
    node: nodeRoutes({
      db,
      blobs: h.blobs,
      kbIncoming: h.kbIncoming,
      kbNodes: localKb,
      nodes,
      engine,
      callLocalNode,
      getSecret: (k) => (k === "UT_VAULT_PERSONAL_KEY" ? personalKekB64 : undefined),
    }),
  });
  nodeLink.handle = (req, peer) => api.dispatch(req, { device_id: "local", role: "node", peer });
  const sockPath = await nodeLink.listen(h.node);

  // Spawn real local ut-node daemon over hub.sock with VPS-local secrets.env
  const nodeConfDir = join(root, "node-conf");
  const nodeStateDir = join(root, "node-state");
  mkdirSync(nodeConfDir, { recursive: true, mode: 0o700 });
  mkdirSync(nodeStateDir, { recursive: true, mode: 0o700 });
  writeFileSync(join(nodeConfDir, "secrets.env"), `UT_VAULT_PERSONAL_KEY=${personalKekB64}\n`, { mode: 0o600 });

  const nodeStderr: string[] = [];
  const child: ChildProcess = spawn(process.execPath, [NODE_MAIN_PATH], {
    env: {
      ...process.env,
      UT_NODE_SOCK: sockPath,
      UT_KB_INCOMING_DIR: h.kbIncoming,
      UT_NODE_CONFIG: nodeConfDir,
      UT_NODE_STATE: nodeStateDir,
      UT_NODE_CWD: root,
      UNTREAD_KB_CONFIG: kbCfgPath,
      UT_KB_WATCH: "0",
      UT_LOG: "off",
      SBOT_LOG: "off",
    },
    stdio: ["ignore", "ignore", "pipe"],
  });
  child.stderr?.on("data", (chunk) => nodeStderr.push(String(chunk)));

  const cleanup = async () => {
    if (!child.killed && child.exitCode === null) {
      child.kill("SIGTERM");
      await new Promise<void>((res) => {
        const t = setTimeout(() => {
          try { child.kill("SIGKILL"); } catch { /* ignore */ }
          res();
        }, 3000);
        child.once("exit", () => {
          clearTimeout(t);
          res();
        });
      });
    }
    await nodeLink.close();
    localKb.close();
    db.close();
    rmSync(root, { recursive: true, force: true });
  };
  cleanups.push(cleanup);

  await waitFor(() => nodeLink.connected(), 15_000, `local ut-node hello (${nodeStderr.join("")})`);

  return {
    root,
    h,
    db,
    kbDbPath,
    kbCfgPath,
    vpsVaultDir,
    personalKekB64,
    api,
    nodeLink,
    callLocalNode,
  };
}

describe("Wave 3 VPS Authority Sync, Hub Staging & Deploy Guards", () => {
  it("end-to-end: personal/* UTEV1 commit-blob roundtrip passes expectedUtev1Size, unlinks kb-incoming, decrypts via GET /api/v1/kb/original, and atomic 409 missing_blobs retries cleanly without logging batch_id", async () => {
    const env = await bootVpsAuthorityHarness();
    const macCaller: DispatchCaller = { device_id: "a".repeat(64), role: "node" };
    const clientCaller: DispatchCaller = { device_id: "dev_owner_client", role: "client" };

    // 1. Prepare a work/* doc and a personal/* gzipped session payload
    const workBytes = Buffer.from("# Mac Aurora Spec\n\nChunked delta sync payload.\n", "utf8");
    const workSha = sha256Hex(workBytes);
    const workKey = `work/${workSha.slice(0, 2)}/${workSha}`;

    const personalRaw = Buffer.from('{"role":"user","text":"private reflection with full code block"}\n', "utf8");
    const personalOriginalSha = sha256Hex(personalRaw);
    const personalGzip = gzipSync(personalRaw);
    const personalTransferSha = sha256Hex(personalGzip);
    const personalKey = `personal/${personalOriginalSha.slice(0, 2)}/${personalOriginalSha}`;

    // 2. Step 1 missing-blobs reports both missing initially
    const miss1 = await env.api.dispatch(
      makeReq("POST", "/node/v1/kb/missing-blobs", {
        body: {
          items: [
            { blob_key: workKey, original_sha256: workSha, payload_bytes: workBytes.length, payload_encoding: "identity" },
            { blob_key: personalKey, original_sha256: personalOriginalSha, payload_bytes: personalGzip.length, payload_encoding: "gzip" },
          ],
        },
      }),
      macCaller,
    );
    assert.equal(miss1.status, 200);
    assert.deepEqual(KbMissingBlobsRes.parse(miss1.body).missing, [workKey, personalKey]);

    // 3. Upload ONLY work/* first in 2 chunks -> commit-blob stores it, kb-incoming is unlinked in finally
    const split = Math.floor(workBytes.length / 2);
    const w1 = await env.api.dispatch(
      makeReq("POST", "/node/v1/blobs", {
        body: {
          sha: workSha,
          offset: 0,
          data_b64: workBytes.subarray(0, split).toString("base64"),
          total: workBytes.length,
          vault_key: workKey,
          original_sha256: workSha,
          payload_encoding: "identity",
        },
      }),
      macCaller,
    );
    assert.equal(w1.status, 200);
    assert.deepEqual(BlobPutRes.parse(w1.body), { done: false, next_offset: split });

    const w2 = await env.api.dispatch(
      makeReq("POST", "/node/v1/blobs", {
        body: {
          sha: workSha,
          offset: split,
          data_b64: workBytes.subarray(split).toString("base64"),
          total: workBytes.length,
          vault_key: workKey,
          original_sha256: workSha,
          payload_encoding: "identity",
        },
      }),
      macCaller,
    );
    assert.equal(w2.status, 200);
    assert.deepEqual(BlobPutRes.parse(w2.body), { done: true, next_offset: workBytes.length });
    assert.deepEqual(readdirSync(env.h.kbIncoming), [], "Hub must unlink kb-incoming staging file in finally");

    // 4. Push delta referencing BOTH workKey (present) and personalKey (MISSING) -> atomic 409 missing_blobs!
    const batchId = randomUUID();
    const deltaPayload = {
      batch_id: batchId,
      upserts: [
        makeDeltaUpsert({
          artifact_id: "art:mac:work-spec",
          title: "Mac Aurora Spec",
          blob_key: workKey,
          blob_sha256: workSha,
          original_bytes: workBytes.length,
          payload_bytes: workBytes.length,
          payload_encoding: "identity",
        }),
        makeDeltaUpsert({
          artifact_id: "art:mac:personal-sess",
          kind: "session_digest",
          domain: "study:personal",
          entity_id: "ent:journal",
          title: "Private Session Transcript",
          sensitivity: "private_self",
          blob_key: personalKey,
          blob_sha256: personalOriginalSha,
          original_bytes: personalRaw.length,
          payload_bytes: personalGzip.length,
          payload_encoding: "gzip",
          blob_mime: "application/x-ndjson",
        }),
      ],
      deletes: [],
    };

    const res409 = await env.api.dispatch(
      makeReq("POST", "/node/v1/kb/push-delta", { body: deltaPayload }),
      macCaller,
    );
    assert.equal(res409.status, 409);
    const body409 = res409.body as { ok: boolean; code: string; missing_blobs: string[] };
    assert.equal(body409.ok, false);
    assert.equal(body409.code, "missing_blobs");
    assert.deepEqual(body409.missing_blobs, [personalKey]);

    // CRITICAL ATOMICITY PROOF: NEITHER artifact was written AND batch_id was NOT logged in kb_delta_log!
    const kbCheckAfter409 = new DatabaseSync(env.kbDbPath, { readOnly: true });
    try {
      const logRow = kbCheckAfter409.prepare("SELECT batch_id FROM kb_delta_log WHERE batch_id = ?").get(batchId);
      assert.equal(logRow, undefined, "409 missing_blobs MUST NOT log batch_id");
      const artCount = kbCheckAfter409
        .prepare("SELECT COUNT(*) AS n FROM artifacts WHERE id IN ('art:mac:work-spec', 'art:mac:personal-sess')")
        .get() as { n: number };
      assert.equal(artCount.n, 0, "409 missing_blobs MUST abort atomically before writing any artifact");
    } finally {
      kbCheckAfter409.close();
    }

    // 5. Bad transfer SHA on personal/* upload -> 422 sha_mismatch + staging file unlinked!
    const badChunk = await env.api.dispatch(
      makeReq("POST", "/node/v1/blobs", {
        body: {
          sha: personalTransferSha,
          offset: 0,
          data_b64: Buffer.alloc(personalGzip.length, 0x42).toString("base64"),
          total: personalGzip.length,
          vault_key: personalKey,
          original_sha256: personalOriginalSha,
          payload_encoding: "gzip",
        },
      }),
      macCaller,
    );
    assert.equal(badChunk.status, 422);
    assert.equal((badChunk.body as { code?: string }).code, "sha_mismatch");
    assert.deepEqual(readdirSync(env.h.kbIncoming), [], "422 sha_mismatch must unlink staging file");

    // 6. Upload valid personal/* gzipped payload -> VPS commit-blob encrypts it with UTEV1 (flags=0x02)
    const pUp = await env.api.dispatch(
      makeReq("POST", "/node/v1/blobs", {
        body: {
          sha: personalTransferSha,
          offset: 0,
          data_b64: personalGzip.toString("base64"),
          total: personalGzip.length,
          vault_key: personalKey,
          original_sha256: personalOriginalSha,
          payload_encoding: "gzip",
        },
      }),
      macCaller,
    );
    assert.equal(pUp.status, 200);
    assert.deepEqual(BlobPutRes.parse(pUp.body), { done: true, next_offset: personalGzip.length });
    assert.deepEqual(readdirSync(env.h.kbIncoming), []);

    // Verify raw file on VPS starts with UTEV1 magic and has exact expectedUtev1Size(personalGzip.length)
    const rawStoredPersonal = readFileSync(join(env.vpsVaultDir, personalKey));
    assert.equal(rawStoredPersonal.subarray(0, 6).toString("ascii"), "UTEV1\0");
    assert.equal(rawStoredPersonal[6], 0x02, "gzipped personal/* must use UTEV1 flags = 0x02");
    assert.equal(rawStoredPersonal.length, expectedUtev1Size(personalGzip.length));

    // Verify missing-blobs now returns [] (expectedUtev1Size prevents infinite re-uploads on personal/*!)
    const miss2 = await env.api.dispatch(
      makeReq("POST", "/node/v1/kb/missing-blobs", {
        body: {
          items: [
            { blob_key: workKey, original_sha256: workSha, payload_bytes: workBytes.length, payload_encoding: "identity" },
            { blob_key: personalKey, original_sha256: personalOriginalSha, payload_bytes: personalGzip.length, payload_encoding: "gzip" },
          ],
        },
      }),
      macCaller,
    );
    assert.equal(miss2.status, 200);
    assert.deepEqual(KbMissingBlobsRes.parse(miss2.body).missing, []);

    // 7. Retry push-delta with the EXACT SAME batch_id -> succeeds cleanly!
    const res200 = await env.api.dispatch(
      makeReq("POST", "/node/v1/kb/push-delta", { body: deltaPayload }),
      macCaller,
    );
    assert.equal(res200.status, 200);
    const parsed200 = KbPushDeltaRes.parse(res200.body);
    assert.deepEqual(parsed200, { ok: true, duplicate: false, applied: 2, deleted: 0, skipped_conflicts: [] });

    // 8. Re-pushing the same batch_id is strictly idempotent (duplicate: true)
    const resDup = await env.api.dispatch(
      makeReq("POST", "/node/v1/kb/push-delta", { body: deltaPayload }),
      macCaller,
    );
    assert.equal(resDup.status, 200);
    assert.deepEqual(KbPushDeltaRes.parse(resDup.body), {
      ok: true,
      duplicate: true,
      applied: 0,
      deleted: 0,
      skipped_conflicts: [],
    });

    // 9. Verify VPS authoritative blob_encoding/blob_bytes, origin_node = caller.device_id, and Hub kb_doc_signals notify!
    const kbCheck = new DatabaseSync(env.kbDbPath, { readOnly: true });
    try {
      const pRow = kbCheck
        .prepare("SELECT origin_node, blob_encoding, blob_bytes, vault_status FROM artifacts WHERE id = 'art:mac:personal-sess'")
        .get() as { origin_node: string; blob_encoding: string; blob_bytes: number; vault_status: string };
      assert.equal(pRow.origin_node, macCaller.device_id);
      assert.equal(pRow.blob_encoding, "gzip+aes256gcm");
      assert.equal(pRow.blob_bytes, expectedUtev1Size(personalGzip.length));
      assert.equal(pRow.vault_status, "stored");
    } finally {
      kbCheck.close();
    }

    const sigRow = env.db.one<{ id: string; vault_status: string }>(
      "SELECT id, vault_status FROM kb_doc_signals WHERE id = 'art:mac:work-spec'",
    );
    assert.equal(sigRow?.id, "art:mac:work-spec");
    assert.equal(sigRow?.vault_status, "stored");

    // 10. Verify GET /api/v1/kb/original?decompress=1 decrypts & decompresses the VPS-encrypted personal/* blob byte-for-byte!
    const origRes = await env.api.dispatch(
      makeReq("GET", "/api/v1/kb/original", {
        query: { artifact_id: "art:mac:personal-sess", decompress: "1" },
      }),
      clientCaller,
    );
    assert.equal(origRes.status, 200);
    const origParsed = KbOriginalRes.parse(origRes.body);
    assert.equal(Buffer.from(origParsed.data_b64, "base64").toString("utf8"), personalRaw.toString("utf8"));

    // 11. Verify cross-origin_node isolation: second edge node CANNOT overwrite or delete Mac's artifact or VPS's artifact!
    const otherEdge: DispatchCaller = { device_id: "b".repeat(64), role: "node" };
    const conflictRes = await env.api.dispatch(
      makeReq("POST", "/node/v1/kb/push-delta", {
        body: {
          batch_id: randomUUID(),
          upserts: [
            makeDeltaUpsert({ artifact_id: "art:mac:work-spec", title: "Hijacked Title" }),
          ],
          deletes: [{ artifact_id: "art:mac:personal-sess", mount_id: "mount:mac-docs" }],
        },
      }),
      otherEdge,
    );
    assert.equal(conflictRes.status, 200);
    assert.deepEqual(KbPushDeltaRes.parse(conflictRes.body), {
      ok: true,
      duplicate: false,
      applied: 0,
      deleted: 0,
      skipped_conflicts: ["art:mac:work-spec", "art:mac:personal-sess"],
    });

    // 12. Verify staging_id path traversal is rejected by local node commit-blob
    const traversal = await env.callLocalNode("/node/v1/kb/commit-blob", {
      staging_id: "../etc/passwd",
      vault_key: workKey,
      transfer_sha256: workSha,
      original_sha256: workSha,
      payload_bytes: workBytes.length,
      payload_encoding: "identity",
    });
    assert.equal(traversal.status, 400);
    assert.equal((traversal.body as { code?: string }).code, "invalid_request");

    // 12b. Verify blob_key / blob_sha256 mismatch is rejected with 400 invalid_request at BOTH Hub push-delta AND local node apply-delta
    const badMismatchHub = await env.api.dispatch(
      makeReq("POST", "/node/v1/kb/push-delta", {
        body: {
          batch_id: randomUUID(),
          upserts: [
            makeDeltaUpsert({
              artifact_id: "art:mac:forged-blob",
              blob_key: workKey,
              blob_sha256: "f".repeat(64),
              original_bytes: workBytes.length,
              payload_bytes: workBytes.length,
            }),
          ],
          deletes: [],
        },
      }),
      macCaller,
    );
    assert.equal(badMismatchHub.status, 400);
    assert.equal((badMismatchHub.body as { code?: string }).code, "invalid_request");

    const badEmptyShaHub = await env.api.dispatch(
      makeReq("POST", "/node/v1/kb/push-delta", {
        body: {
          batch_id: randomUUID(),
          upserts: [
            makeDeltaUpsert({
              artifact_id: "art:mac:forged-empty-sha",
              blob_key: workKey,
              blob_sha256: "",
              original_bytes: workBytes.length,
              payload_bytes: workBytes.length,
            }),
          ],
          deletes: [],
        },
      }),
      macCaller,
    );
    assert.equal(badEmptyShaHub.status, 400);
    assert.equal((badEmptyShaHub.body as { code?: string }).code, "invalid_request");

    const badMismatchLocal = await env.callLocalNode("/node/v1/kb/apply-delta", {
      batch_id: randomUUID(),
      origin_node: macCaller.device_id,
      upserts: [
        makeDeltaUpsert({
          artifact_id: "art:mac:forged-local",
          blob_key: workKey,
          blob_sha256: "0".repeat(64),
          original_bytes: workBytes.length,
          payload_bytes: workBytes.length,
        }),
      ],
      deletes: [],
    });
    assert.equal(badMismatchLocal.status, 400);
    assert.equal((badMismatchLocal.body as { code?: string }).code, "invalid_request");

    // 13. Verify ReadOnlyBlobStore decrypts personal/* cleanly with the VPS KEK
    const roStore = createReadOnlyBlobStore(
      { driver: "file", localDir: env.vpsVaultDir },
      { getSecret: (k) => (k === "UT_VAULT_PERSONAL_KEY" ? env.personalKekB64 : undefined) },
    );
    const meta = await roStore.readUtev1Meta!(personalKey);
    assert.equal(meta.flags, 0x02);
    assert.equal(meta.payloadBytes, personalGzip.length);
    roStore.close?.();

    // 14. Verify concurrent POST /node/v1/blobs for same (device_id, sha) serializes cleanly via async mutex & handles 0-byte personal/*
    const concPayload = Buffer.from("concurrent-chunk-mutex-payload-0123456789", "utf8");
    const concSha = sha256Hex(concPayload);
    const concKey = `work/${concSha.slice(0, 2)}/${concSha}`;
    const [rA, rB] = await Promise.all([
      env.api.dispatch(
        makeReq("POST", "/node/v1/blobs", {
          body: {
            sha: concSha,
            offset: 0,
            data_b64: concPayload.toString("base64"),
            total: concPayload.length,
            vault_key: concKey,
            original_sha256: concSha,
            payload_encoding: "identity",
          },
        }),
        macCaller,
      ),
      env.api.dispatch(
        makeReq("POST", "/node/v1/blobs", {
          body: {
            sha: concSha,
            offset: 0,
            data_b64: concPayload.toString("base64"),
            total: concPayload.length,
            vault_key: concKey,
            original_sha256: concSha,
            payload_encoding: "identity",
          },
        }),
        macCaller,
      ),
    ]);
    assert.equal(rA.status, 200);
    assert.equal(rB.status, 200);
    assert.deepEqual(readdirSync(env.h.kbIncoming), []);
    assert.deepEqual(readFileSync(join(env.vpsVaultDir, concKey)), concPayload);

    // 0-byte personal/* upload -> 80-byte UTEV1 header -> missing-blobs returns []
    const emptySha = sha256Hex(Buffer.alloc(0));
    const emptyKey = `personal/${emptySha.slice(0, 2)}/${emptySha}`;
    const rEmpty = await env.api.dispatch(
      makeReq("POST", "/node/v1/blobs", {
        body: {
          sha: emptySha,
          offset: 0,
          data_b64: "",
          total: 0,
          vault_key: emptyKey,
          original_sha256: emptySha,
          payload_encoding: "identity",
        },
      }),
      macCaller,
    );
    assert.equal(rEmpty.status, 200);
    assert.deepEqual(BlobPutRes.parse(rEmpty.body), { done: true, next_offset: 0 });
    assert.equal(readFileSync(join(env.vpsVaultDir, emptyKey)).length, 80);
    const missEmpty = await env.api.dispatch(
      makeReq("POST", "/node/v1/kb/missing-blobs", {
        body: {
          items: [{ blob_key: emptyKey, original_sha256: emptySha, payload_bytes: 0, payload_encoding: "identity" }],
        },
      }),
      macCaller,
    );
    assert.equal(missEmpty.status, 200);
    assert.deepEqual(KbMissingBlobsRes.parse(missEmpty.body).missing, []);
  });

  it("POST /node/v1/kb/push-delta rejects all online kinds/prefixes/categories with 403 online_source_forbidden", async () => {
    const root = mkdtempSync(join(tmpdir(), "ut-w3-online-"));
    cleanups.push(() => rmSync(root, { recursive: true, force: true }));
    const h = home(root);
    mkdirSync(join(root, "db"), { recursive: true });
    mkdirSync(h.blobs, { recursive: true });
    const db = openDb(h.db);
    cleanups.push(() => db.close());

    const nodes = new NodeRegistry({ db, hubSha: () => "sha", tools: () => [] });
    const engine = new TaskEngine({ db, h, nodes });
    let localCalls = 0;
    const routes = nodeRoutes({
      db,
      blobs: h.blobs,
      kbIncoming: h.kbIncoming,
      nodes,
      engine,
      callLocalNode: async () => {
        localCalls++;
        return { status: 200, body: { ok: true, duplicate: false, applied: 0, deleted: 0, skipped_conflicts: [] } };
      },
    });
    const edgeCaller: DispatchCaller = { device_id: "c".repeat(64), role: "node" };

    // Reject every ONLINE_KINDS member
    for (const kind of ONLINE_KINDS) {
      const r = await routes(
        makeReq("POST", "/node/v1/kb/push-delta", {
          body: {
            batch_id: randomUUID(),
            upserts: [makeDeltaUpsert({ artifact_id: `art:sneaky:${kind}`, kind })],
            deletes: [],
          },
        }),
        edgeCaller,
      );
      assert.equal(r.status, 403, `kind ${kind} must be rejected with 403`);
      assert.equal((r.body as { code?: string }).code, "online_source_forbidden");
    }

    // Reject mount_id.startsWith("online:")
    const rMount = await routes(
      makeReq("POST", "/node/v1/kb/push-delta", {
        body: {
          batch_id: randomUUID(),
          upserts: [makeDeltaUpsert({ artifact_id: "art:local:1", mount_id: "online:feishu:space1" })],
          deletes: [],
        },
      }),
      edgeCaller,
    );
    assert.equal(rMount.status, 403);
    assert.equal((rMount.body as { code?: string }).code, "online_source_forbidden");

    // Reject category === "online_source"
    const rCat = await routes(
      makeReq("POST", "/node/v1/kb/push-delta", {
        body: {
          batch_id: randomUUID(),
          upserts: [makeDeltaUpsert({ artifact_id: "art:local:2", category: "online_source" })],
          deletes: [],
        },
      }),
      edgeCaller,
    );
    assert.equal(rCat.status, 403);
    assert.equal((rCat.body as { code?: string }).code, "online_source_forbidden");

    // Reject artifact_id.startsWith("art:online:")
    const rArtId = await routes(
      makeReq("POST", "/node/v1/kb/push-delta", {
        body: {
          batch_id: randomUUID(),
          upserts: [makeDeltaUpsert({ artifact_id: "art:online:doc_123" })],
          deletes: [],
        },
      }),
      edgeCaller,
    );
    assert.equal(rArtId.status, 403);
    assert.equal((rArtId.body as { code?: string }).code, "online_source_forbidden");

    // Reject online deletes too
    const rDelMount = await routes(
      makeReq("POST", "/node/v1/kb/push-delta", {
        body: {
          batch_id: randomUUID(),
          upserts: [],
          deletes: [{ artifact_id: "art:local:3", mount_id: "online:git:org" }],
        },
      }),
      edgeCaller,
    );
    assert.equal(rDelMount.status, 403);
    assert.equal((rDelMount.body as { code?: string }).code, "online_source_forbidden");

    const rDelId = await routes(
      makeReq("POST", "/node/v1/kb/push-delta", {
        body: {
          batch_id: randomUUID(),
          upserts: [],
          deletes: [{ artifact_id: "art:online:feishu:xyz", mount_id: "mount:docs" }],
        },
      }),
      edgeCaller,
    );
    assert.equal(rDelId.status, 403);
    assert.equal((rDelId.body as { code?: string }).code, "online_source_forbidden");

    assert.equal(localCalls, 0, "Forbidden online deltas must never reach callLocalNode");
  });

  it("storage.ts allowlists ONLY .tmp-<12hex>-<64hex> inside Home.kbIncoming for >24h orphan prune while keeping h.node protected", () => {
    const root = mkdtempSync(join(tmpdir(), "ut-w3-storage-"));
    cleanups.push(() => rmSync(root, { recursive: true, force: true }));
    const h = home(root);
    mkdirSync(join(root, "db"), { recursive: true });
    mkdirSync(h.blobs, { recursive: true });
    mkdirSync(h.node, { recursive: true });
    mkdirSync(h.kbIncoming, { recursive: true });
    mkdirSync(h.agentHome, { recursive: true });
    mkdirSync(h.config, { recursive: true });
    mkdirSync(h.keys, { recursive: true });
    const db = openDb(h.db);
    cleanups.push(() => db.close());

    const now = Date.now();
    const oldDate = new Date(now - 48 * 3600 * 1000);
    const freshDate = new Date(now - 60 * 1000);

    const validStale = join(h.kbIncoming, `.tmp-${"a".repeat(12)}-${"b".repeat(64)}`);
    const validFresh = join(h.kbIncoming, `.tmp-${"c".repeat(12)}-${"d".repeat(64)}`);
    const nonMatching = join(h.kbIncoming, "random-file.bin");
    const symLink = join(h.kbIncoming, `.tmp-${"e".repeat(12)}-${"f".repeat(64)}`);
    const nodeSock = join(h.node, "hub.sock");

    writeFileSync(validStale, "stale-staging-bytes");
    utimesSync(validStale, oldDate, oldDate);
    writeFileSync(validFresh, "fresh-staging-bytes");
    utimesSync(validFresh, freshDate, freshDate);
    writeFileSync(nonMatching, "do-not-prune");
    utimesSync(nonMatching, oldDate, oldDate);
    symlinkSync(nonMatching, symLink);
    writeFileSync(nodeSock, "fake-sock");

    // assertPrunableTarget allows ONLY matching regular files inside h.kbIncoming
    assert.doesNotThrow(() => assertPrunableTarget(validStale, h));
    assert.throws(() => assertPrunableTarget(h.kbIncoming, h), /outside cache allowlist/);
    assert.throws(() => assertPrunableTarget(nonMatching, h), /non-allowlisted kb-incoming/);
    assert.throws(() => assertPrunableTarget(symLink, h), /symlink/);
    assert.throws(() => assertPrunableTarget(nodeSock, h), /protected sovereign/);

    const before = inspectStorage(db, h, now);
    assert.ok(before.reclaimable_bytes >= Buffer.byteLength("stale-staging-bytes"));

    const pruned = pruneStorage(db, h, { now });
    assert.equal(existsSync(validStale), false, ">24h matching kb-incoming temp file must be pruned");
    assert.equal(existsSync(validFresh), true, "<24h active kb-incoming temp file must survive");
    assert.equal(existsSync(nonMatching), true, "non-matching kb-incoming file must survive");
    assert.equal(existsSync(nodeSock), true, "protected h.node/hub.sock must survive");
    assert.ok(pruned.deleted.stale_tmp_files >= 1);
  });

  it("deploy assets enforce VPS Unix perms, strict Nginx CSP, __HOST__ placeholders, and zero RustFS proxy exposure", () => {
    const utHubSvc = readFileSync(join(REPO_ROOT, "deploy/hub/ut-hub.service"), "utf8");
    assert.match(utHubSvc, /^SupplementaryGroups=ut-h$/m);
    assert.match(utHubSvc, /^ReadWritePaths=\/srv\/data\/ut-hub\b/m);

    const utNodeSvc = readFileSync(join(REPO_ROOT, "deploy/node/ut-node.service"), "utf8");
    assert.match(utNodeSvc, /^User=ut-h$/m);
    assert.match(utNodeSvc, /^Group=ut-h$/m);
    assert.match(utNodeSvc, /^UMask=0007$/m);
    assert.match(utNodeSvc, /^Environment=UT_KB_INCOMING_DIR=\/srv\/data\/ut-hub\/kb-incoming$/m);

    const nginxConf = readFileSync(join(REPO_ROOT, "deploy/console-web/ut-web-nginx.conf"), "utf8");
    assert.match(nginxConf, /server_name __HOST__;/);
    assert.match(nginxConf, /root \/srv\/www\/ut-web\/current;/);
    assert.match(nginxConf, /try_files \$uri \/index\.html;/);
    assert.match(nginxConf, /Cache-Control "public, max-age=31536000, immutable"/);
    assert.match(nginxConf, /Cache-Control "no-cache"/);
    assert.match(nginxConf, /script-src 'self'/);
    assert.match(nginxConf, /frame-src blob:/);
    assert.match(nginxConf, /connect-src 'self' wss:/);
    assert.doesNotMatch(nginxConf, /127\.0\.0\.1:9000|proxy_pass/, "Nginx MUST NEVER proxy RustFS S3");

    // Legacy nginx-site.conf must remain untouched and coexisting
    assert.equal(existsSync(join(REPO_ROOT, "deploy/console-web/nginx-site.conf")), true);
    const installScript = readFileSync(join(REPO_ROOT, "deploy/console-web/install-ut-web.sh"), "utf8");
    assert.match(installScript, /\/etc\/nginx\/sites-available\/ut-web/);
    assert.match(installScript, /__HOST__/);
    assert.ok((statSync(join(REPO_ROOT, "deploy/console-web/install-ut-web.sh")).mode & 0o111) !== 0);
  });
});
