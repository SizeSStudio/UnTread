// Wave R1 (ARCH-06 / AR-02) integration tests for Hub in-process local read-only KB transport:
// 1. Local kb.sqlite works end-to-end when node/ is completely offline (kb_search, kb-status, GET/POST kb-query, matter timeline)
//    plus explicit remote-mode fallback to federated /node/v1/kb/query.
// 2. Concurrent heavy writes to kb.sqlite (external reindex) + concurrent ut.db inbox/approvals writes + kb_search: 0 SQLITE_BUSY.
// 3. `others` column calls are hard-denied at hub with 0 local SQLite queries and 0 fallback node requests.
import { test } from "node:test";
import assert from "node:assert/strict";
import { execFile, execFileSync, spawn } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { PROTOCOL } from "../../protocol/version.ts";
import type { Hello } from "../../protocol/node/hello.ts";
import { KB_TOOLS, type KbCapability, type KbQueryReq, type KbQueryRes } from "../../protocol/node/kb.ts";
import { createApi } from "../src/api/index.ts";
import { memoryKbStatus } from "../src/api/itself-status.ts";
import { openDb, type Db } from "../src/db/db.ts";
import type { Home } from "../src/home.ts";
import { createLocalKbTransport, LOCAL_KB_DEVICE_ID } from "../src/kb/local-transport.ts";
import type { NodePeer } from "../src/link/session.ts";
import { NodeRegistry } from "../src/tasks/nodes.ts";
import { nodeTools } from "../src/tasks/tools.ts";
import { registerBuiltinTools } from "../src/tools/builtin.ts";
import { registerKbTools, setKbNodes } from "../src/tools/kb.ts";
import { callTool, toolNamed, type KbNodeTransport, type ToolCtx } from "../src/tools/registry.ts";
import { colOf } from "../src/turn.ts";
import { w1dHome } from "./w1d-helpers.ts";

const execFileAsync = promisify(execFile);
const KB_CLI_PATH = fileURLToPath(new URL("../../kb/src/cli.ts", import.meta.url));

registerBuiltinTools();
registerKbTools();

let runSeq = 0;

function makeCtx(db: Db, h: Home, src: string, lane: string, kbNodes?: KbNodeTransport): ToolCtx {
  const run_id = `r_local_kb_${++runSeq}`;
  db.run(
    "INSERT INTO runs(id, lane, session_key, role, tier, status, started) VALUES (?, ?, ?, 'main', 'chat', 'running', ?)",
    run_id, lane, lane, Date.now(),
  );
  return {
    db, h, run_id, lane, src, col: colOf(src),
    turn: { channel: "client", surface: "client", src },
    kbNodes,
    replies: 0,
  };
}

/**
 * Build a real local kb.json + kb.sqlite inside h.root using `kb/src/cli.ts ingest --skip-online`
 * so hub/test never imports writable kb/src/db.ts or kb/src/ingest.ts (import-check read-only boundary).
 */
async function seedLocalKb(h: Home): Promise<{ cfgPath: string; dbPath: string }> {
  const kbRoot = join(h.root, "kb-fixture");
  const reposDir = join(kbRoot, "repos");
  const auroraDir = join(reposDir, "aurora-core");
  const dataDir = join(h.root, "kb");
  mkdirSync(join(auroraDir, "docs", "design"), { recursive: true });
  mkdirSync(dataDir, { recursive: true });

  writeFileSync(
    join(auroraDir, "docs", "design", "01-protocol.md"),
    [
      "# Aurora Core Gateway",
      "Date: 2026-05-01",
      "## 核心原则",
      "- **双库物理隔离**：采用 QuantumRelay 协议并在本地保持 ut.db 与 kb.sqlite 物理双库分离。",
      "- **只读直连优先**：Hub 同进程优先以 SQLITE_OPEN_READONLY 直连本机索引库。",
      "## 已否决",
      "- 合并为单文件数据库 → 备份体积膨胀且写锁影响交互延迟，一律否决。",
    ].join("\n"),
    "utf8",
  );

  execFileSync("git", ["-C", auroraDir, "init", "-q"]);
  execFileSync("git", ["-C", auroraDir, "config", "user.name", "FictionalDev"]);
  execFileSync("git", ["-C", auroraDir, "config", "user.email", "ut@localhost"]);
  execFileSync("git", ["-C", auroraDir, "add", "-A"]);
  execFileSync("git", ["-C", auroraDir, "commit", "-q", "-m", "feat: add QuantumRelay architecture doc"]);

  const dbPath = join(dataDir, "kb.sqlite");
  const cfgPath = join(h.root, "kb.json");
  const cfg = {
    dbPath,
    snapshotHtmlPath: join(dataDir, "inspector-snapshot.html"),
    mcpLogPath: join(dataDir, "mcp-usage.jsonl"),
    wikiViewDir: join(dataDir, "wiki-view"),
    sessionLookbackDays: 30,
    maxFileBytes: 5_000_000,
    excludePatterns: ["/(?:\\.git|node_modules)/"],
    owner: {
      name: "FictionalOwner",
      aliases: ["FictionalDev"],
      defaultWorkDomain: "work:main",
      entityId: "ent:person:owner",
    },
    routingRules: {
      defaultWorkDomain: "work:main",
    },
    repoRoots: [{ path: reposDir, domain: "work:main", org: "Aurora" }],
    wikiMounts: [],
    agentLogSources: [],
    onlineSources: [],
  };
  writeFileSync(cfgPath, JSON.stringify(cfg, null, 2), "utf8");

  await execFileAsync(process.execPath, [KB_CLI_PATH, "--config", cfgPath, "ingest", "--skip-online"]);

  // Seed one persisted compatibility claim row directly (Wave 4-A retired regex auto-claim extraction while keeping read-only claims compat).
  const rwKb = new DatabaseSync(dbPath);
  try {
    rwKb
      .prepare(
        `INSERT INTO claims(claim_key, domain, entity_id, topic, text, status, doc_date, sensitivity)
         VALUES('compat:quantum-relay', 'work:main', 'ent:repo:aurora-core', 'QuantumRelay', 'All relay frames remain end-to-end encrypted.', 'active', '2026-12-01', 'public_work')`,
      )
      .run();
  } finally {
    rwKb.close();
  }

  return { cfgPath, dbPath };
}

function makeFakePeer(handler: (path: string, body: unknown) => { status: number; body: unknown }): NodePeer {
  return {
    request: async (_method, path, body) => {
      const out = handler(path, body);
      return { t: "res", id: 1, status: out.status, body: out.body };
    },
  };
}

const REMOTE_KB_CAP: KbCapability = {
  version: "0.5.0",
  ready: true,
  artifacts: 88,
  entities: 9,
  claims: 14,
  events: 12,
  views: 1,
  lastIngestAt: "2026-11-30T10:00:00Z",
  tools: [...KB_TOOLS],
};

function makeHello(kb?: KbCapability): Hello {
  return {
    version: PROTOCOL.current,
    sha: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    os: "darwin",
    agents: [],
    capabilities: {},
    quotas: {},
    ...(kb ? { kb } : {}),
  };
}

test("Case 1: local kb.sqlite serves kb_search, kb-status, GET/POST kb-query, and matter timeline while node/ is offline; remote switch falls back", async () => {
  const h = await w1dHome("kb-local-offline");
  const { dbPath } = await seedLocalKb(h);
  const db = openDb(h.db);

  // NodeRegistry has ZERO online nodes
  const nodes = new NodeRegistry({ db, hubSha: () => "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", tools: nodeTools });
  assert.equal(nodes.kbNode(), undefined);

  const transport = createLocalKbTransport({ homeRoot: h.root, fallback: nodes, env: {} });
  setKbNodes(transport);
  const api = createApi({
    db,
    blobs: h.blobs,
    hubSha: () => "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    kbNodes: transport,
    itself: { status: { kbNodes: transport } },
  });

  try {
    // 1. kb_search tool works directly against local read-only kb.sqlite
    const kbSearch = toolNamed("kb_search")!;
    const out = await callTool(
      kbSearch,
      { query: "QuantumRelay" },
      makeCtx(db, h, "owner@client", "console:main", transport),
    );
    assert.match(out, /^<kb_context tool="kb_search" scope="owner" node="local" hits="[1-9]\d*" untrusted="external_corpus">/);
    assert.ok(out.includes("Aurora Core Gateway"));

    // Confirm zero write attempts into kb.sqlite (mcp_calls remains 0)
    const roCheck = new DatabaseSync(dbPath, { readOnly: true });
    try {
      const nCalls = Number((roCheck.prepare("SELECT COUNT(*) AS n FROM mcp_calls").get() as { n: number }).n);
      assert.equal(nCalls, 0, "local read-only queries must never write mcp_calls");
    } finally {
      roCheck.close();
    }

    // 2. GET /api/v1/memory/kb-status reports online local KB even though node/ is offline
    const stRes = await api.dispatch(
      { t: "req", id: 1, method: "GET", path: "/api/v1/memory/kb-status" },
      { device_id: "cli", role: "client" },
    );
    assert.equal(stRes.status, 200);
    const stBody = stRes.body as { connected: boolean; nodeId: string | null; nodeName: string | null; kb: KbCapability | null };
    assert.equal(stBody.connected, true);
    assert.equal(stBody.nodeId, LOCAL_KB_DEVICE_ID);
    assert.equal(stBody.nodeName, "本机知识库");
    assert.equal(stBody.kb?.ready, true);
    assert.ok((stBody.kb?.artifacts ?? 0) > 0);
    assert.equal(memoryKbStatus(db, transport).connected, true);

    // 3. Both GET and POST /api/v1/memory/kb-query work
    const getQueryRes = await api.dispatch(
      { t: "req", id: 2, method: "GET", path: "/api/v1/memory/kb-query", query: { tool: "kb_search", q: "QuantumRelay" } },
      { device_id: "cli", role: "client" },
    );
    assert.equal(getQueryRes.status, 200);
    const getBody = getQueryRes.body as { ok: boolean; connected: boolean; hitCount?: number; text?: string };
    assert.equal(getBody.ok, true);
    assert.equal(getBody.connected, true);
    assert.ok((getBody.hitCount ?? 0) > 0);
    assert.ok(getBody.text?.includes("Aurora Core Gateway"));

    const postQueryRes = await api.dispatch(
      { t: "req", id: 3, method: "POST", path: "/api/v1/memory/kb-query", body: { tool: "kb_search", q: "QuantumRelay", limit: 5 } },
      { device_id: "cli", role: "client" },
    );
    assert.equal(postQueryRes.status, 200);
    const postBody = postQueryRes.body as { ok: boolean; connected: boolean; hitCount?: number; text?: string };
    assert.equal(postBody.ok, true);
    assert.equal(postBody.connected, true);
    assert.ok((postBody.hitCount ?? 0) > 0);
    assert.ok(postBody.text?.includes("Aurora Core Gateway"));

    // 4. Bind matter_kb and query GET /api/v1/matters/:id/timeline
    const mRes = db.run(
      "INSERT INTO matters(title, domain, status, keys_json, opened_at, last_activity_at) VALUES (?, 'work', 'active', ?, ?, ?)",
      "Aurora Gateway Rollout", JSON.stringify(["aurora-core", "QuantumRelay"]), Date.now(), Date.now(),
    );
    const matterId = Number(mRes.lastInsertRowid);
    const bindRes = await api.dispatch(
      {
        t: "req", id: 4, method: "POST", path: `/api/v1/matters/${matterId}/kb`,
        body: { entity_id: "ent:repo:aurora-core", entity_name: "aurora-core" },
        client_op_id: "op_bind_aurora_1",
      },
      { device_id: "cli", role: "client" },
    );
    assert.equal(bindRes.status, 200);

    const tlRes = await api.dispatch(
      { t: "req", id: 5, method: "GET", path: `/api/v1/matters/${matterId}/timeline` },
      { device_id: "cli", role: "client" },
    );
    assert.equal(tlRes.status, 200);
    const tlBody = tlRes.body as { kb: { connected: boolean; error: string | null }; items: { id: string }[] };
    assert.equal(tlBody.kb.connected, true);
    assert.equal(tlBody.kb.error, null);
    const ids = tlBody.items.map((x) => x.id);
    assert.ok(ids.some((id) => id.startsWith("kb_doc:")), `expected kb_doc:* in ${JSON.stringify(ids)}`);
    assert.ok(ids.some((id) => id.startsWith("claim:")), `expected claim:* in ${JSON.stringify(ids)}`);
    assert.ok(ids.some((id) => id.startsWith("kb_event:")), `expected kb_event:* in ${JSON.stringify(ids)}`);

    // 5. Fallback switches (`mode: "remote"` and `UT_KB_LOCAL=0`) route transparently to online remote node
    db.run(
      "INSERT INTO devices(id, public_key, name, role, created_at) VALUES (?,?,?,?,?)",
      "dev_remote1", Buffer.alloc(32, 9), "RemoteMac", "node", 1000,
    );
    let remoteHits = 0;
    nodes.hello(
      "dev_remote1",
      makeHello(REMOTE_KB_CAP),
      makeFakePeer((_path, body) => {
        remoteHits++;
        const req = body as KbQueryReq;
        const res: KbQueryRes = {
          ok: true,
          text: `remote-federated-hit:${req.tool}`,
          hitCount: 1,
          returnedTokens: 20,
          fullDocsTokens: 100,
          scope: req.scope,
          latencyMs: 2,
        };
        return { status: 200, body: res };
      }),
    );

    const remoteModeTransport = createLocalKbTransport({ homeRoot: h.root, fallback: nodes, mode: "remote", env: {} });
    assert.equal(remoteModeTransport.localStatus(), undefined);
    assert.equal(remoteModeTransport.kbNode()?.deviceId, "dev_remote1");
    const remoteOut = await callTool(
      kbSearch,
      { query: "QuantumRelay" },
      makeCtx(db, h, "owner@client", "console:main", remoteModeTransport),
    );
    assert.ok(remoteOut.includes('node="dev_remote1"'));
    assert.ok(remoteOut.includes("remote-federated-hit:kb_search"));
    assert.equal(remoteHits, 1);

    const envDisabledTransport = createLocalKbTransport({ homeRoot: h.root, fallback: nodes, env: { UT_KB_LOCAL: "0" } });
    assert.equal(envDisabledTransport.localStatus(), undefined);
    assert.equal(envDisabledTransport.kbNode()?.deviceId, "dev_remote1");
    const envOut = await callTool(
      kbSearch,
      { query: "QuantumRelay" },
      makeCtx(db, h, "owner@client", "console:main", envDisabledTransport),
    );
    assert.ok(envOut.includes('node="dev_remote1"'));
    assert.equal(remoteHits, 2);
    remoteModeTransport.close();
    envDisabledTransport.close();
  } finally {
    setKbNodes(undefined);
    transport.close();
    db.close();
  }
});

test("Case 2: heavy concurrent kb.sqlite writes + ut.db inbox/approvals writes + local kb_search produce 0 SQLITE_BUSY", async () => {
  const h = await w1dHome("kb-dual-db-busy");
  const { dbPath } = await seedLocalKb(h);
  const db = openDb(h.db);
  const transport = createLocalKbTransport({ homeRoot: h.root, env: {} });

  // External child process writes 2,000 synthetic chunks into kb.sqlite across 20 transactions while parent writes ut.db.
  const writerScript = `
    import { DatabaseSync } from "node:sqlite";
    const db = new DatabaseSync(process.argv[1]);
    db.exec("PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 5000;");
    const insArt = db.prepare(
      "INSERT OR REPLACE INTO artifacts(id, kind, category, domain, entity_id, mount_id, uri, title, summary, mtime, bytes, parsed_chars, sensitivity) VALUES (?, 'markdown', 'repo_doc', 'work:main', 'ent:repo:aurora-core', 'stress', ?, ?, 'stress', ?, 64, 64, 'public_work')"
    );
    const insChunk = db.prepare(
      "INSERT INTO chunks(artifact_id, domain, entity_id, ord, heading, raw_text, est_tokens) VALUES (?, 'work:main', 'ent:repo:aurora-core', ?, ?, ?, 16)"
    );
    const total = 2000;
    const batch = 100;
    for (let base = 0; base < total; base += batch) {
      db.exec("BEGIN IMMEDIATE");
      for (let i = base; i < base + batch; i++) {
        const aid = "art:stress:" + i;
        insArt.run(aid, "/tmp/stress/" + i + ".md", "Stress Doc " + i, Date.now());
        insChunk.run(aid, 0, "Section " + i, "QuantumRelay synthetic dual-db concurrency slice #" + i);
      }
      db.exec("COMMIT");
    }
    db.close();
  `;

  try {
    const childDone = new Promise<{ code: number | null; stderr: string }>((resolve, reject) => {
      const child = spawn(process.execPath, ["--input-type=module", "-e", writerScript, dbPath], {
        stdio: ["ignore", "ignore", "pipe"],
      });
      const errBuf: Buffer[] = [];
      child.stderr.on("data", (c: Buffer) => errBuf.push(c));
      child.once("error", reject);
      child.once("close", (code) => resolve({ code, stderr: Buffer.concat(errBuf).toString("utf8") }));
    });

    const kbSearch = toolNamed("kb_search")!;
    const now = Date.now();
    for (let i = 0; i < 200; i++) {
      db.run(
        "INSERT INTO inbox(lane, kind, source, source_msg_id, payload_json, ts) VALUES (?, 'user', 'console', ?, ?, ?)",
        "console:main", `msg_stress_${i}`, JSON.stringify({ text: `stress-${i}` }), now + i,
      );
      db.run(
        "INSERT INTO approvals(kind, origin_lane, title, status, ts) VALUES ('send', 'console:main', ?, 'pending', ?)",
        `stress approval ${i}`, now + i,
      );
      if (i % 10 === 0) {
        const out = await callTool(
          kbSearch,
          { query: "QuantumRelay" },
          makeCtx(db, h, "owner@client", "console:main", transport),
        );
        assert.match(out, /^<kb_context tool="kb_search" scope="owner" node="local"/);
      }
    }

    const childRes = await childDone;
    assert.equal(childRes.code, 0, `kb writer child failed: ${childRes.stderr}`);
    assert.equal(db.one<{ n: number }>("SELECT COUNT(*) AS n FROM inbox WHERE source_msg_id LIKE 'msg_stress_%'")?.n, 200);
    assert.equal(db.one<{ n: number }>("SELECT COUNT(*) AS n FROM approvals WHERE title LIKE 'stress approval %'")?.n, 200);
  } finally {
    transport.close();
    db.close();
  }
});

test("Case 4: others column is hard-denied at hub with 0 local queries and 0 fallback node requests", async () => {
  const h = await w1dHome("kb-local-others-deny");
  await seedLocalKb(h);
  const db = openDb(h.db);

  let fallbackRequestCount = 0;
  let localQueryCount = 0;
  const fakeFallback: KbNodeTransport = {
    kbNode: () => ({ deviceId: "dev_remote1", kb: REMOTE_KB_CAP }),
    request: async () => {
      fallbackRequestCount++;
      return { status: 200, body: {} };
    },
  };
  const baseTransport = createLocalKbTransport({ homeRoot: h.root, fallback: fakeFallback, env: {} });
  const spyTransport: KbNodeTransport = {
    kbNode: () => baseTransport.kbNode(),
    request: async (device, method, path, body, timeoutMs) => {
      if (device === LOCAL_KB_DEVICE_ID) localQueryCount++;
      return baseTransport.request(device, method, path, body, timeoutMs);
    },
  };

  try {
    // Sanity check: local KB is indeed ready before testing denial
    assert.equal(spyTransport.kbNode()?.deviceId, LOCAL_KB_DEVICE_ID);

    const kbSearch = toolNamed("kb_search")!;
    const out1 = await callTool(
      kbSearch,
      { query: "QuantumRelay" },
      makeCtx(db, h, "other@feishu:chat", "feishu:chat:oc_fake", spyTransport),
    );
    assert.match(out1, /^error:/);

    const out2 = await kbSearch.exec!(
      { query: "QuantumRelay" },
      makeCtx(db, h, "other@feishu:chat", "feishu:chat:oc_fake", spyTransport),
    );
    assert.match(out2, /^error:/);

    assert.equal(localQueryCount, 0, "others column must execute 0 local SQLite KB queries");
    assert.equal(fallbackRequestCount, 0, "others column must execute 0 fallback node requests");
  } finally {
    baseTransport.close();
    db.close();
  }
});

test("Case 5: localStatus reflects external WAL commits immediately without 2s stale cache, and invalid args.scope fails closed to work_only", async () => {
  const h = await w1dHome("kb-local-wal-cache");
  const { dbPath } = await seedLocalKb(h);
  const transport = createLocalKbTransport({ homeRoot: h.root, env: {} });

  // Hold a separate WAL writer connection open so commits append to kb.sqlite-wal without checkpointing kb.sqlite.
  const writer = new DatabaseSync(dbPath);
  writer.exec("PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 5000;");

  try {
    const st0 = transport.localStatus();
    assert.ok(st0 && st0.ready);
    const baseCount = st0.artifacts;

    // Seed a study:personal artifact in WAL mode (committed ONLY to -wal, inside the 2s STATUS_CACHE_MS window)
    writer.prepare(
      `INSERT INTO artifacts(id, kind, category, domain, mount_id, uri, title, summary, mtime, bytes, parsed_chars, headings_json, sensitivity)
       VALUES ('art:wal:commit1', 'markdown', 'wiki_note', 'study:personal', 'wal', '/tmp/wal1.md', 'WAL Private Doc', 'wal', ?, 64, 64, '[]', 'private_self')`,
    ).run(Date.now());

    // Immediately call localStatus() well within 2s -> MUST observe baseCount + 1 via -wal/-shm fingerprint
    const st1 = transport.localStatus();
    assert.equal(st1?.artifacts, baseCount + 1, "localStatus must reflect new WAL commit immediately without waiting 2s");

    // Also test a commit right after PASSIVE checkpoint (WAL frame overwritten without growing -wal file size)
    writer.exec("PRAGMA wal_checkpoint(PASSIVE);");
    writer.prepare(
      `INSERT INTO artifacts(id, kind, category, domain, mount_id, uri, title, summary, mtime, bytes, parsed_chars, headings_json, sensitivity)
       VALUES ('art:wal:commit2', 'markdown', 'repo_doc', 'work:main', 'wal', '/tmp/wal2.md', 'WAL Work Doc', 'wal', ?, 64, 64, '[]', 'public_work')`,
    ).run(Date.now());

    const st2 = transport.localStatus();
    assert.equal(st2?.artifacts, baseCount + 2, "localStatus must reflect WAL commit immediately even after PASSIVE checkpoint");

    // Invalid explicit args.scope ("work-only" typo) under owner ceiling MUST fail closed to work_only
    const res = await transport.request(LOCAL_KB_DEVICE_ID, "POST", "/node/v1/kb/query", {
      tool: "kb_overview",
      scope: "owner",
      args: { scope: "work-only" },
    });
    assert.equal(res.status, 200);
    const body = res.body as KbQueryRes;
    assert.equal(body.ok, true);
    assert.equal(body.scope, "work_only", "invalid explicit args.scope must fail closed to work_only");
    assert.ok(!body.text.includes("study:personal"), "fail-closed work_only must hide study:personal");
  } finally {
    writer.close();
    transport.close();
  }
});

test("Case 6: Hub LocalKbTransport refuses RW fallback on WAL-without-shm crash state, guides ut kb recover, and recovers cleanly", async () => {
  const h = await w1dHome("kb-local-wal-crash");
  const { cfgPath, dbPath } = await seedLocalKb(h);
  const transport = createLocalKbTransport({ homeRoot: h.root, env: {} });

  // Simulate crash: uncheckpointed -wal without -shm
  const w = new DatabaseSync(dbPath);
  w.exec("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;");
  w.prepare("INSERT OR REPLACE INTO meta(key, val) VALUES ('hub_crash_test', 'alive')").run();
  const crashed = join(h.root, "kb", "crashed.sqlite");
  copyFileSync(dbPath, crashed);
  copyFileSync(`${dbPath}-wal`, `${crashed}-wal`);
  w.close();
  rmSync(dbPath, { force: true });
  rmSync(`${dbPath}-wal`, { force: true });
  rmSync(`${dbPath}-shm`, { force: true });
  renameSync(crashed, dbPath);
  renameSync(`${crashed}-wal`, `${dbPath}-wal`);
  assert.ok(existsSync(`${dbPath}-wal`) && statSync(`${dbPath}-wal`).size > 0);
  assert.equal(existsSync(`${dbPath}-shm`), false);

  try {
    assert.equal(transport.localStatus(), undefined);
    const res = await transport.request(LOCAL_KB_DEVICE_ID, "POST", "/node/v1/kb/query", {
      tool: "kb_overview",
      scope: "owner",
    });
    assert.equal(res.status, 503);
    assert.match(JSON.stringify(res.body), /ut kb recover/);
    assert.equal(existsSync(`${dbPath}-shm`), false, "Hub RO transport must not create -shm in crash state");

    // Recover via kb CLI recover subcommand and verify transport immediately resumes
    await execFileAsync(process.execPath, [KB_CLI_PATH, "--config", cfgPath, "recover"]);
    const st = transport.localStatus();
    assert.equal(st?.ready, true);
  } finally {
    transport.close();
  }
});
