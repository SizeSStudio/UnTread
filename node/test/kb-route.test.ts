// End-to-end tests for /node/v1/kb/query and Hello.kb on sbot-node (100% synthetic/fictional data).
import { afterEach, test } from "node:test";
import assert from "node:assert/strict";
import { createHash, randomBytes } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { KbApplyL3Res, KbApplyMetaRes, KbCapability, KbQueryRes, KbRenderPreviewRes } from "../../protocol/node/kb.ts";
import { compactDb, openKb, recoverDb } from "../../kb/src/index.ts";
import { DocMetaError } from "../../kb/src/curation/override.ts";
import { cjkTokenize } from "../../kb/src/tokenize.ts";
import { encryptBufferUtev1, UTEV1_FLAG_RAW } from "../../kb/src/vault/envelope.ts";
import { createBlobStore } from "../../kb/src/vault/store.ts";
import { createReadOnlyBlobStore } from "../../kb/src/vault/read.ts";
import { loadNodeSecrets } from "../src/config.ts";
import { createNodeKb } from "../src/kb.ts";
import { FakeHub, until } from "./fakes/fake-hub.ts";
import { runNode, type Stop } from "../src/main.ts";

process.env.SBOT_LOG = "off";
const cleanups: (() => Promise<void>)[] = [];
afterEach(async () => {
  for (const fn of cleanups.splice(0)) await fn();
});

function createSyntheticKb(root: string): string {
  const cfgPath = join(root, "kb.json");
  const dbPath = join(root, "kb.sqlite");
  const cfg = {
    dbPath,
    snapshotHtmlPath: join(root, "snapshot.html"),
    mcpLogPath: join(root, "mcp.jsonl"),
    wikiViewDir: join(root, "wiki-view"),
    sessionLookbackDays: 7,
    maxFileBytes: 1_000_000,
    excludePatterns: [],
    repoRoots: [],
    wikiMounts: [],
    agentLogSources: [],
    watchDirs: [],
  };
  writeFileSync(cfgPath, JSON.stringify(cfg, null, 2));

  const opened = openKb(cfgPath);
  try {
    const db = opened.db;
    const now = Date.now();
    db.prepare(
      "INSERT INTO entities(id, kind, domain, name, summary, aliases_json, meta_json, source, updated_at) VALUES(?,?,?,?,?,?,?,?,?)",
    ).run("ent:nimbus", "project", "work:acme", "Project Nimbus", "Fictional relay & queue project", JSON.stringify(["Nimbus", "Acme"]), "{}", "seed", new Date(now).toISOString());

    const addDoc = (id: string, kind: string, domain: string, entityId: string | null, title: string, body: string, sensitivity: string) => {
      db.prepare(
        `INSERT INTO artifacts(id, kind, category, domain, entity_id, mount_id, uri, title, summary, mtime, bytes, parsed_chars, headings_json, parse_status, parse_note, content_sha256, duplicate_of, last_seen_run, sensitivity)
         VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)`,
      ).run(id, kind, "repo_doc", domain, entityId, "test", `/tmp/fictional/${id}`, title, body.slice(0, 80), now, body.length, body.length, JSON.stringify([title]), "ok", "", "", null, "run_test", sensitivity);
      const r = db.prepare(
        "INSERT INTO chunks(artifact_id, domain, entity_id, ord, heading, raw_text, est_tokens) VALUES(?,?,?,?,?,?,?)",
      ).run(id, domain, entityId, 0, title, body, 40);
      db.prepare("INSERT INTO chunks_fts(rowid, heading_tok, body_tok) VALUES(?,?,?)").run(
        r.lastInsertRowid,
        cjkTokenize(title),
        cjkTokenize(body),
      );
    };

    addDoc("art:work:nimbus", "markdown", "work:acme", "ent:nimbus", "Nimbus Relay Architecture", "Noise NK handshake and queue design for Project Nimbus", "public_work");
    addDoc("art:priv:journal", "markdown", "study:personal", null, "Personal Reflection Diary", "private_journal_token_777 quiet personal reflection", "private_self");
    addDoc("art:online:feishu:dm:oc_demo", "feishu_dm", "work:acme", "ent:nimbus", "私聊 · 测试同事", "private_dm_secret_token_999 私人安排与敏感细节", "private_self");
    db.prepare("INSERT OR REPLACE INTO meta(key, val) VALUES('last_ingest_at', ?)").run(new Date(now).toISOString());
  } finally {
    opened.close();
  }
  return cfgPath;
}

async function bootNode(kbConfigPath: string) {
  const root = mkdtempSync(join(tmpdir(), "sbn-kb-"));
  mkdirSync(join(root, "conf"), { recursive: true });
  mkdirSync(join(root, "state"), { recursive: true });
  const hub = new FakeHub();
  const sock = join(root, "hub.sock");
  await hub.listen(sock);
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    SBOT_NODE_STATE: join(root, "state"),
    SBOT_NODE_CONFIG: join(root, "conf"),
    SBOT_LOG: "off",
    SBOT_NODE_CWD: root,
    UNTREAD_KB_CONFIG: kbConfigPath,
    UT_KB_WATCH: "0",
  };
  const stop: Stop = { now: false };
  const done = runNode({ target: { kind: "local", path: sock }, stop, agents: [], env });
  await until(() => hub.hellos.length > 0, 10_000, "node hello");
  let closed = false;
  const end = async () => {
    if (closed) return;
    closed = true;
    stop.now = true;
    await hub.close();
    await done;
  };
  cleanups.push(end);
  return { root, hub, end };
}

test("POST /node/v1/kb/query: Hello.kb advertised, valid queries work, work_only blocks private_self & feishu_dm even if args.scope tries to widen, unknown tool returns 400", async () => {
  const kbRoot = mkdtempSync(join(tmpdir(), "sbn-kb-data-"));
  const cfgPath = createSyntheticKb(kbRoot);
  const s = await bootNode(cfgPath);

  const hello0 = s.hub.hellos[0];
  assert.ok(hello0);
  const helloKb = KbCapability.parse(hello0.kb);
  assert.equal(helloKb.ready, true);
  assert.equal(helloKb.artifacts, 3);
  assert.equal(helloKb.entities, 1);
  assert.ok(helloKb.tools.includes("kb_search"));

  // Valid work_only query hits public_work doc
  const rWork = await s.hub.request("POST", "/node/v1/kb/query", {
    tool: "kb_search",
    args: { query: "Nimbus Relay" },
    scope: "work_only",
    client: "untread-hub",
  });
  assert.equal(rWork.status, 200);
  const workBody = KbQueryRes.parse(rWork.body);
  assert.equal(workBody.ok, true);
  assert.equal(workBody.scope, "work_only");
  assert.ok(workBody.hitCount >= 1);
  assert.match(workBody.text, /Nimbus Relay Architecture/);

  // work_only MUST block feishu_dm even when args.scope attempts to widen to "owner"
  const rDmBlocked = await s.hub.request("POST", "/node/v1/kb/query", {
    tool: "kb_search",
    args: { query: "private_dm_secret_token_999", scope: "owner" },
    scope: "work_only",
  });
  assert.equal(rDmBlocked.status, 200);
  const dmBlocked = KbQueryRes.parse(rDmBlocked.body);
  assert.equal(dmBlocked.scope, "work_only");
  assert.equal(dmBlocked.hitCount, 0);
  assert.doesNotMatch(dmBlocked.text, /private_dm_secret_token_999/);

  // work_only MUST block study:personal private_self doc
  const rPrivBlocked = await s.hub.request("POST", "/node/v1/kb/query", {
    tool: "kb_search",
    args: { query: "private_journal_token_777" },
    scope: "work_only",
  });
  assert.equal(rPrivBlocked.status, 200);
  assert.equal(KbQueryRes.parse(rPrivBlocked.body).hitCount, 0);

  // Same DM query under owner scope succeeds (proving data exists and work_only enforced privacy)
  const rDmOwner = await s.hub.request("POST", "/node/v1/kb/query", {
    tool: "kb_search",
    args: { query: "private_dm_secret_token_999" },
    scope: "owner",
  });
  assert.equal(rDmOwner.status, 200);
  const dmOwner = KbQueryRes.parse(rDmOwner.body);
  assert.equal(dmOwner.scope, "owner");
  assert.ok(dmOwner.hitCount >= 1);

  // Reject unknown tool and invalid scope with 400
  const rBadTool = await s.hub.request("POST", "/node/v1/kb/query", {
    tool: "kb_delete",
    args: {},
    scope: "owner",
  });
  assert.equal(rBadTool.status, 400);

  const rBadScope = await s.hub.request("POST", "/node/v1/kb/query", {
    tool: "kb_overview",
    args: {},
    scope: "root",
  });
  assert.equal(rBadScope.status, 400);

  await s.end();
});

test("POST /node/v1/kb/query: unconfigured node omits Hello.kb, returns 503 on valid query, and still returns 400 on unknown tool", async () => {
  const s = await bootNode("");
  const hello0 = s.hub.hellos[0];
  assert.ok(hello0);
  assert.equal(hello0.kb, undefined);

  const r503 = await s.hub.request("POST", "/node/v1/kb/query", {
    tool: "kb_overview",
    args: {},
    scope: "work_only",
  });
  assert.equal(r503.status, 503);

  const r400 = await s.hub.request("POST", "/node/v1/kb/query", {
    tool: "kb_drop_all",
    args: {},
    scope: "work_only",
  });
  assert.equal(r400.status, 400);

  await s.end();
});

test("KB config discovery prioritizes $UT_HOME/kb.json -> ~/.config/ut/kb.json -> $SBOT_HOME/kb.json -> ~/.config/sbot/kb.json", async () => {
  const { resolveKbConfigPath } = await import("../../kb/src/config.ts");
  const { resolveNodeKbConfig } = await import("../src/kb.ts");
  const base = mkdtempSync(join(tmpdir(), "kb-brand-paths-"));
  const utHome = join(base, "ut-home");
  const sbotHome = join(base, "sbot-home");
  const fakeHome = join(base, "home");
  const utCfg = join(fakeHome, ".config", "ut");
  const sbotCfg = join(fakeHome, ".config", "sbot");
  for (const d of [utHome, sbotHome, utCfg, sbotCfg]) mkdirSync(d, { recursive: true });
  writeFileSync(join(sbotCfg, "kb.json"), "{}");
  assert.equal(resolveKbConfigPath(undefined, { HOME: fakeHome }), join(sbotCfg, "kb.json"));
  assert.equal(resolveNodeKbConfig(undefined, { HOME: fakeHome }), join(sbotCfg, "kb.json"));

  writeFileSync(join(sbotHome, "kb.json"), "{}");
  assert.equal(resolveKbConfigPath(undefined, { HOME: fakeHome, SBOT_HOME: sbotHome }), join(sbotHome, "kb.json"));
  assert.equal(resolveNodeKbConfig(undefined, { HOME: fakeHome, SBOT_HOME: sbotHome }), join(sbotHome, "kb.json"));

  writeFileSync(join(utCfg, "kb.json"), "{}");
  assert.equal(resolveKbConfigPath(undefined, { HOME: fakeHome, SBOT_HOME: sbotHome }), join(utCfg, "kb.json"));
  assert.equal(resolveNodeKbConfig(undefined, { HOME: fakeHome, SBOT_HOME: sbotHome }), join(utCfg, "kb.json"));

  writeFileSync(join(utHome, "kb.json"), "{}");
  assert.equal(resolveKbConfigPath(undefined, { HOME: fakeHome, UT_HOME: utHome, SBOT_HOME: sbotHome }), join(utHome, "kb.json"));
  assert.equal(resolveNodeKbConfig(undefined, { HOME: fakeHome, UT_HOME: utHome, SBOT_HOME: sbotHome }), join(utHome, "kb.json"));
});

test("createNodeKb uses short-lived RO handles (never pins WAL on compact) and refuses RW fallback on WAL-without-shm crash state", () => {
  const kbRoot = mkdtempSync(join(tmpdir(), "sbn-kb-ro-"));
  const cfgPath = createSyntheticKb(kbRoot);
  const dbPath = join(kbRoot, "kb.sqlite");
  const nodeKb = createNodeKb({ configPath: cfgPath, watch: false });
  try {
    // Query once and leave nodeKb alive & idle
    assert.equal(nodeKb.status()?.ready, true);
    const q = nodeKb.query({ tool: "kb_search", args: { query: "Nimbus Relay" }, scope: "work_only" });
    assert.equal(q.status, 200);

    // Writer appends WAL frames and compacts while nodeKb is still alive -> walBusy === 0 & walBytesAfter === 0!
    const w = new DatabaseSync(dbPath);
    w.exec("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;");
    for (let i = 0; i < 20; i++) {
      w.prepare("INSERT OR REPLACE INTO meta(key, val) VALUES (?, ?)").run(`n_pad_${i}`, "z".repeat(2000));
    }
    const cRes = compactDb(w);
    assert.equal(cRes.walBusy, 0, "idle NodeKb must not pin WAL frames");
    assert.equal(cRes.walBytesAfter, 0);
    w.close();

    // Simulate crash state (-wal present, -shm missing) -> NodeKb refuses RW fallback and guides `ut kb recover`
    const w2 = new DatabaseSync(dbPath);
    w2.exec("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;");
    w2.prepare("INSERT OR REPLACE INTO meta(key, val) VALUES ('crash_node', 'ok')").run();
    const crashed = join(kbRoot, "crashed.sqlite");
    copyFileSync(dbPath, crashed);
    copyFileSync(`${dbPath}-wal`, `${crashed}-wal`);
    w2.close();
    rmSync(dbPath, { force: true });
    rmSync(`${dbPath}-wal`, { force: true });
    rmSync(`${dbPath}-shm`, { force: true });
    renameSync(crashed, dbPath);
    renameSync(`${crashed}-wal`, `${dbPath}-wal`);
    assert.ok(existsSync(`${dbPath}-wal`) && statSync(`${dbPath}-wal`).size > 0);
    assert.equal(existsSync(`${dbPath}-shm`), false);

    assert.equal(nodeKb.status(), undefined);
    const blocked = nodeKb.query({ tool: "kb_overview", args: {}, scope: "owner" });
    assert.equal(blocked.status, 503);
    assert.match(JSON.stringify(blocked.body), /ut kb recover/);
    assert.equal(existsSync(`${dbPath}-shm`), false, "NodeKb RO handle must not create -shm in crash state");

    // Recover and confirm NodeKb works immediately
    const rec = recoverDb(dbPath);
    assert.equal(rec.quickCheck, "ok");
    assert.equal(rec.walBytesAfter, 0);
    assert.equal(nodeKb.status()?.ready, true);
  } finally {
    nodeKb.close();
    rmSync(kbRoot, { recursive: true, force: true });
  }
});

test("loadNodeSecrets loads $UT_NODE_SECRETS or $UT_NODE_CONFIG/secrets.env into memory Map without mutating process.env", () => {
  const root = mkdtempSync(join(tmpdir(), "sbn-secrets-"));
  try {
    const confDir = join(root, "conf");
    mkdirSync(confDir, { recursive: true });
    writeFileSync(
      join(confDir, "secrets.env"),
      '# comment\nUT_S3_ACCESS_KEY="demo-access-key"\nexport UT_S3_SECRET_KEY=\'demo-secret-key\'\nUT_VAULT_PERSONAL_KEY=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\n',
      { mode: 0o600 },
    );
    const map1 = loadNodeSecrets({ UT_NODE_CONFIG: confDir });
    assert.equal(map1.get("UT_S3_ACCESS_KEY"), "demo-access-key");
    assert.equal(map1.get("UT_S3_SECRET_KEY"), "demo-secret-key");
    assert.equal(map1.get("UT_VAULT_PERSONAL_KEY"), "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=");
    assert.equal(process.env.UT_S3_ACCESS_KEY, undefined);
    assert.equal(process.env.UT_VAULT_PERSONAL_KEY, undefined);

    const explicitFile = join(root, "override-secrets.env");
    writeFileSync(explicitFile, 'UT_S3_ACCESS_KEY="explicit-key"\n', { mode: 0o600 });
    const map2 = loadNodeSecrets({ UT_NODE_CONFIG: confDir, UT_NODE_SECRETS: explicitFile });
    assert.equal(map2.get("UT_S3_ACCESS_KEY"), "explicit-key");
    assert.equal(map2.has("UT_S3_SECRET_KEY"), false);

    // Missing file returns empty map cleanly
    const map3 = loadNodeSecrets({ UT_NODE_CONFIG: join(root, "missing") });
    assert.equal(map3.size, 0);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("createNodeKb applyMeta/applyL3 enforce validation, DocMetaError mapping, and bounded write-lock timeout -> 503 kb_busy", async () => {
  const kbRoot = mkdtempSync(join(tmpdir(), "sbn-kb-write-"));
  const cfgPath = createSyntheticKb(kbRoot);
  let releaseFirst!: () => void;
  const firstStarted = new Promise<void>((res) => {
    releaseFirst = res;
  });
  let unblockFirst!: () => void;
  const holdFirst = new Promise<void>((res) => {
    unblockFirst = res;
  });
  let callCount = 0;

  const nodeKb = createNodeKb({
    configPath: cfgPath,
    watch: false,
    applyMetaTimeoutMs: 40,
    applyL3TimeoutMs: 40,
    writeOps: {
      applyDocMetaOverride: async (_db, input) => {
        if (input.artifact_id === "art:conflict") {
          throw new DocMetaError("conflicting_meta", "pin_canonical 与 legacy 冲突");
        }
        if (input.artifact_id === "art:missing") {
          throw new DocMetaError("not_found", "文档不存在");
        }
        callCount++;
        if (callCount === 1) {
          releaseFirst();
          await holdFirst;
        }
        return {
          ok: true,
          doc: {
            id: input.artifact_id,
            entity_id: input.entity_id ?? null,
            domain: "work:acme",
            kind: "markdown",
            title: "Nimbus Relay Architecture",
            uri: "/tmp/fictional/art:work:nimbus",
            doc_class: input.doc_class ?? "tech_spec",
            lifecycle_status: input.lifecycle_status ?? "canonical",
            lifecycle_source: "human",
            superseded_by: null,
            doc_family_id: "fam:nimbus",
            version_label: "v1",
            version_count: 1,
            pin_canonical: Boolean(input.pin_canonical),
            inbox_state: "none",
            classification_source: "l1_human",
            entity_confidence: 1,
            vault_status: "none",
            blob_mime: "text/markdown",
            original_bytes: 0,
            mtime: 1_700_000_000_000,
          },
          affected_docs: [],
          rule_applied_count: 0,
          wiki_queued: true,
        };
      },
      applyL3Results: async (_db, items) => ({
        ok: true,
        applied: items.length,
        skipped_stale: 0,
        updated_docs: [],
      }),
    },
  });

  try {
    // 1) Invalid payload -> 400 invalid_request
    const badMeta = await nodeKb.applyMeta({ artifact_id: "" });
    assert.equal(badMeta.status, 400);
    assert.equal((badMeta.body as { code?: string }).code, "invalid_request");

    const badL3 = await nodeKb.applyL3({ items: [] });
    assert.equal(badL3.status, 400);
    assert.equal((badL3.body as { code?: string }).code, "invalid_request");

    // 2) DocMetaError -> 409 conflicting_meta and 404 not_found
    const conflict = await nodeKb.applyMeta({ artifact_id: "art:conflict", pin_canonical: true, lifecycle_status: "legacy" });
    assert.equal(conflict.status, 409);
    assert.equal((conflict.body as { code?: string }).code, "conflicting_meta");

    const missing = await nodeKb.applyMeta({ artifact_id: "art:missing", doc_class: "tech_spec" });
    assert.equal(missing.status, 404);
    assert.equal((missing.body as { code?: string }).code, "not_found");

    // 3) Concurrent write waiting past timeout -> 503 kb_busy; first still completes and subsequent writes succeed
    const firstP = nodeKb.applyMeta({ artifact_id: "art:work:nimbus", pin_canonical: true });
    await firstStarted;
    const busyMeta = await nodeKb.applyMeta({ artifact_id: "art:work:nimbus", doc_class: "decision_final" });
    assert.equal(busyMeta.status, 503);
    assert.equal((busyMeta.body as { code?: string }).code, "kb_busy");

    const busyL3 = await nodeKb.applyL3({
      items: [{
        artifact_id: "art:work:nimbus",
        expected_content_sha256: "a".repeat(64),
        expected_blob_sha256: "",
        cache_key: "b".repeat(64),
        taxonomy_version: "kb1.0-v1",
        model: "ut-light",
        entity_id: "ent:nimbus",
        doc_class: "tech_spec",
        confidence: 0.9,
        reason: "ok",
      }],
    });
    assert.equal(busyL3.status, 503);
    assert.equal((busyL3.body as { code?: string }).code, "kb_busy");

    unblockFirst();
    const firstRes = await firstP;
    assert.equal(firstRes.status, 200);

    // Queue recovers cleanly after timeout
    const afterL3 = await nodeKb.applyL3({
      items: [{
        artifact_id: "art:work:nimbus",
        expected_content_sha256: "a".repeat(64),
        expected_blob_sha256: "",
        cache_key: "b".repeat(64),
        taxonomy_version: "kb1.0-v1",
        model: "ut-light",
        entity_id: "ent:nimbus",
        doc_class: "tech_spec",
        confidence: 0.9,
        reason: "ok",
      }],
    });
    assert.equal(afterL3.status, 200);
    assert.equal(KbApplyL3Res.parse(afterL3.body).applied, 1);
  } finally {
    nodeKb.close();
    rmSync(kbRoot, { recursive: true, force: true });
  }
});

test("POST /node/v1/kb/apply-meta & apply-l3 are wired on local node over hub.sock", async () => {
  const kbRoot = mkdtempSync(join(tmpdir(), "sbn-kb-wire-"));
  const cfgPath = createSyntheticKb(kbRoot);
  const s = await bootNode(cfgPath);
  try {
    // apply-l3 passes schema validation and hits local node handler (stale sha skipped cleanly)
    const rL3 = await s.hub.request("POST", "/node/v1/kb/apply-l3", {
      items: [{
        artifact_id: "art:work:nimbus",
        expected_content_sha256: "c".repeat(64),
        expected_blob_sha256: "",
        cache_key: "d".repeat(64),
        taxonomy_version: "kb1.0-v1",
        model: "ut-light",
        entity_id: "ent:nimbus",
        doc_class: "tech_spec",
        confidence: 0.88,
        reason: "matches nimbus spec",
      }],
    });
    assert.equal(rL3.status, 200);
    const l3Body = KbApplyL3Res.parse(rL3.body);
    assert.equal(l3Body.ok, true);

    // apply-meta validates body (400 on bad payload) and applies pin_canonical via local node handler
    const rBadMeta = await s.hub.request("POST", "/node/v1/kb/apply-meta", { artifact_id: "" });
    assert.equal(rBadMeta.status, 400);

    const rMeta = await s.hub.request("POST", "/node/v1/kb/apply-meta", {
      artifact_id: "art:work:nimbus",
      pin_canonical: true,
    });
    assert.equal(rMeta.status, 200);
    const metaBody = KbApplyMetaRes.parse(rMeta.body);
    assert.equal(metaBody.ok, true);
    assert.equal(metaBody.doc.id, "art:work:nimbus");
    assert.equal(metaBody.doc.pin_canonical, true);
    assert.equal(metaBody.doc.lifecycle_status, "canonical");

    // render-preview is wired on local node over hub.sock (400 on bad payload, 409 when source not archived to Vault)
    const rBadPrev = await s.hub.request("POST", "/node/v1/kb/render-preview", { artifact_id: "" });
    assert.equal(rBadPrev.status, 400);
    const rUnarchivedPrev = await s.hub.request("POST", "/node/v1/kb/render-preview", {
      artifact_id: "art:work:nimbus",
      scope: "owner",
    });
    assert.equal(rUnarchivedPrev.status, 409);
    assert.equal((rUnarchivedPrev.body as { code: string }).code, "vault_not_ready");
  } finally {
    await s.end();
    rmSync(kbRoot, { recursive: true, force: true });
  }
});

test("createNodeKb drainVaultOnce catches resolveIngestBlobStore throws cleanly and resets draining flag", async () => {
  const kbRoot = mkdtempSync(join(tmpdir(), "sbn-kb-drain-"));
  const cfgPath = createSyntheticKb(kbRoot);
  // Enable vault block in kb.json so drainVaultOnce executes
  const rawCfg = JSON.parse(await import("node:fs").then((fs) => fs.readFileSync(cfgPath, "utf8"))) as Record<string, unknown>;
  rawCfg.vault = { driver: "file", localDir: join(kbRoot, "vault") };
  writeFileSync(cfgPath, JSON.stringify(rawCfg, null, 2));

  let resolveAttempts = 0;
  let drainCalls = 0;
  let closeCalls = 0;
  const logged: string[] = [];

  const nodeKb = createNodeKb({
    configPath: cfgPath,
    watch: false,
    log: (msg) => logged.push(msg),
    writeOps: {
      resolveIngestBlobStore: () => {
        resolveAttempts++;
        if (resolveAttempts === 1) {
          throw new Error("simulated VaultKeyMissingError during store init");
        }
        return {
          owned: true,
          store: {
            driver: "file",
            head: async () => ({ exists: false, bytes: 0 }),
            getRange: async () => ({ data: Buffer.alloc(0), total: 0 }),
            getStream: async () => { throw new Error("unused"); },
            putBuffer: async () => ({ key: "", storedBytes: 0, skippedDuplicate: false }),
            putFile: async () => ({ key: "", storedBytes: 0, skippedDuplicate: false }),
            close: () => { closeCalls++; },
          },
        };
      },
      drainVaultUploadQueue: async () => {
        drainCalls++;
        return { processed: 0, uploaded: 0, retried: 0, failed: 0, droppedStale: 0 };
      },
    },
  });

  try {
    // First call throws inside resolveIngestBlobStore -> must NOT reject unhandled and must reset `draining`
    await assert.doesNotReject(() => nodeKb.drainVaultOnce());
    assert.equal(resolveAttempts, 1);
    assert.equal(drainCalls, 0);
    assert.ok(logged.some((m) => m.includes("vault queue drain failed")));

    // Second call runs normally (proving `draining` did not deadlock) and closes owned store
    await assert.doesNotReject(() => nodeKb.drainVaultOnce());
    assert.equal(resolveAttempts, 2);
    assert.equal(drainCalls, 1);
    assert.equal(closeCalls, 1);
  } finally {
    nodeKb.close();
    rmSync(kbRoot, { recursive: true, force: true });
  }
});

test("Wave 4-B POST /node/v1/kb/render-preview renders work & UTEV1 personal/* previews, enforces scope, caches hits, and maps 503/400", async () => {
  const root = mkdtempSync(join(tmpdir(), "sbn-kb-preview-"));
  const confDir = join(root, "conf");
  const vaultDir = join(root, "vault");
  mkdirSync(confDir, { recursive: true });
  const kek = randomBytes(32);
  const kekB64 = kek.toString("base64");
  writeFileSync(join(confDir, "secrets.env"), `UT_VAULT_PERSONAL_KEY=${kekB64}\n`, { mode: 0o600 });

  const cfgPath = join(root, "kb.json");
  const dbPath = join(root, "kb.sqlite");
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
      watchDirs: [],
      vault: { driver: "file", localDir: vaultDir },
    }),
  );

  const workBytes = Buffer.from("WORK_PPTX_BYTES", "utf8");
  const workSha = createHash("sha256").update(workBytes).digest("hex");
  const workKey = `work/${workSha.slice(0, 2)}/${workSha}`;

  const privBytes = Buffer.from("PRIVATE_DOCX_BYTES", "utf8");
  const privSha = createHash("sha256").update(privBytes).digest("hex");
  const privKey = `personal/${privSha.slice(0, 2)}/${privSha}`;
  const privEnc = encryptBufferUtev1(privBytes, { blobKey: privKey, kek, flags: UTEV1_FLAG_RAW });

  const mdBytes = Buffer.from("# Plain Markdown\n", "utf8");
  const mdSha = createHash("sha256").update(mdBytes).digest("hex");
  const mdKey = `work/${mdSha.slice(0, 2)}/${mdSha}`;

  const store = createBlobStore({ driver: "file", localDir: vaultDir }, { getSecret: (k) => (k === "UT_VAULT_PERSONAL_KEY" ? kekB64 : undefined) });
  await store.putBuffer(workKey, workBytes);
  await store.putBuffer(privKey, privEnc);
  await store.putBuffer(mdKey, mdBytes);
  store.close?.();

  const opened = openKb(cfgPath);
  const now = Date.now();
  const ins = opened.db.prepare(`
    INSERT INTO artifacts(
      id, kind, category, domain, entity_id, mount_id, uri, title, summary, mtime, bytes,
      parsed_chars, sensitivity, vault_status, blob_key, blob_sha256, blob_encoding, blob_bytes, original_bytes, blob_mime
    ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
  `);
  ins.run(
    "art:work:deck", "pptx", "office_doc", "work:acme", null, "m1", "/docs/roadmap.pptx", "Roadmap", "", now, workBytes.length,
    10, "public_work", "stored", workKey, workSha, "identity", workBytes.length, workBytes.length,
    "application/vnd.openxmlformats-officedocument.presentationml.presentation",
  );
  ins.run(
    "art:priv:memo", "docx", "office_doc", "study:personal", null, "m2", "/personal/memo.docx", "Private Memo", "", now, privBytes.length,
    10, "private_self", "stored", privKey, privSha, "aes256gcm", privEnc.length, privBytes.length,
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
  );
  ins.run(
    "art:work:md", "markdown", "repo_doc", "work:acme", null, "m1", "/docs/readme.md", "Readme", "", now, mdBytes.length,
    10, "public_work", "stored", mdKey, mdSha, "identity", mdBytes.length, mdBytes.length, "text/markdown",
  );
  opened.close();

  const workPdf = Buffer.from("%PDF-1.4\n% WORK_PREVIEW_PDF\n%%EOF\n", "ascii");
  const privPdf = Buffer.from("%PDF-1.4\n% PRIV_PREVIEW_PDF\n%%EOF\n", "ascii");
  let runnerCalls = 0;

  const nodeKb = createNodeKb({
    configPath: cfgPath,
    watch: false,
    env: { ...process.env, UT_NODE_CONFIG: confDir },
    writeOps: {
      runSoffice: async (p) => {
        runnerCalls++;
        const rawIn = readFileSync(p.inPath);
        writeFileSync(join(p.outDir, "input.pdf"), rawIn.equals(privBytes) ? privPdf : workPdf);
      },
    },
  });

  try {
    // 1) Bad request body -> 400
    const bad = await nodeKb.renderPreview({ artifact_id: "" });
    assert.equal(bad.status, 400);

    // 2) Unsupported format (.md) -> 400 unsupported_preview_format
    const unsup = await nodeKb.renderPreview({ artifact_id: "art:work:md", sha: mdSha, scope: "owner" });
    assert.equal(unsup.status, 400);
    assert.equal((unsup.body as { code: string }).code, "unsupported_preview_format");

    // 3) Work .pptx render -> 200 cached=false, then 2nd call cached=true with 0 extra soffice runs
    const r1 = await nodeKb.renderPreview({ artifact_id: "art:work:deck", sha: workSha, scope: "work_only" });
    assert.equal(r1.status, 200);
    const p1 = KbRenderPreviewRes.parse(r1.body);
    assert.equal(p1.preview_key, `preview/${workSha.slice(0, 2)}/${workSha}.pdf`);
    assert.equal(p1.blob_encoding, "identity");
    assert.equal(p1.cached, false);
    assert.equal(runnerCalls, 1);

    const r2 = await nodeKb.renderPreview({ artifact_id: "art:work:deck", sha: workSha, scope: "work_only" });
    assert.equal(r2.status, 200);
    assert.equal(KbRenderPreviewRes.parse(r2.body).cached, true);
    assert.equal(runnerCalls, 1);

    // 4) Private .docx under work_only -> 404 (filtered out by resolveArtifactBlob scope)
    const rPrivDenied = await nodeKb.renderPreview({ artifact_id: "art:priv:memo", sha: privSha, scope: "work_only" });
    assert.equal(rPrivDenied.status, 404);

    // 5) Private .docx under owner -> 200 UTEV1-encrypted personal/preview/*
    const rPrivOk = await nodeKb.renderPreview({ artifact_id: "art:priv:memo", sha: privSha, scope: "owner" });
    assert.equal(rPrivOk.status, 200);
    const pPriv = KbRenderPreviewRes.parse(rPrivOk.body);
    assert.equal(pPriv.preview_key, `personal/preview/${privSha.slice(0, 2)}/${privSha}.pdf`);
    assert.equal(pPriv.blob_encoding, "aes256gcm");
    assert.equal(pPriv.cached, false);

    // Disk file is UTEV1 ciphertext and decrypts cleanly via ReadOnlyBlobStore
    const rawDisk = readFileSync(join(vaultDir, pPriv.preview_key));
    assert.equal(rawDisk.subarray(0, 6).toString("ascii"), "UTEV1\0");
    assert.equal(rawDisk.includes(Buffer.from("PRIV_PREVIEW_PDF")), false);
    const ro = createReadOnlyBlobStore({ driver: "file", localDir: vaultDir }, { getSecret: (k) => (k === "UT_VAULT_PERSONAL_KEY" ? kekB64 : undefined) });
    const dec = await ro.getRange(pPriv.preview_key, 0, privPdf.length, { decrypt: true });
    assert.deepEqual(dec.data, privPdf);
    ro.close?.();

    // 6) Missing soffice binary returns 503 preview_unavailable cleanly over live hub.sock too
    const nodeKbMissing = createNodeKb({
      configPath: cfgPath,
      watch: false,
      env: { ...process.env, UT_NODE_CONFIG: confDir },
      writeOps: { sofficeBin: join(root, "missing-soffice-bin") },
    });
    try {
      // Remove cached work preview so it attempts soffice
      rmSync(join(vaultDir, p1.preview_key));
      const r503 = await nodeKbMissing.renderPreview({ artifact_id: "art:work:deck", sha: workSha, scope: "owner" });
      assert.equal(r503.status, 503);
      assert.equal((r503.body as { code: string }).code, "preview_unavailable");
    } finally {
      nodeKbMissing.close();
    }
  } finally {
    nodeKb.close();
    rmSync(root, { recursive: true, force: true });
  }
});
