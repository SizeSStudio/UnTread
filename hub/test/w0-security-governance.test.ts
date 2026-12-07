// Wave 0-B end-to-end security & governance tests against a real local kb.sqlite:
// 1. Personal mount (`study:personal`) is tagged `private_self` and strictly isolated from work threads (`non_sensitive`)
//    and `work_only` lanes, while remaining visible to the owner's personal thread (`owner`).
// 2. `GET /api/v1/memory/kb-board` loads real claims across all statuses (fixes `status: "all"` SQL empty-result bug),
//    filters by `q` (topic/text/entity name) and `stage`, and merges `kb_claim_governance` overrides.
// 3. `GET /api/v1/memory/kb-query` forwards `topic` (for `kb_claims`) and `target` (for `kb_browse`) accurately.
import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { KbBoardRes, KbClaimGovernanceRes, MemoryKbQueryRes } from "../../protocol/api/itself.ts";
import type { Req } from "../../protocol/frames.ts";
import { createApi, type DispatchCaller } from "../src/api/index.ts";
import { useConfigDir } from "../src/config/load.ts";
import { openDb, type Db } from "../src/db/db.ts";
import type { Home } from "../src/home.ts";
import { createLocalKbTransport } from "../src/kb/local-transport.ts";
import { registerKbTools } from "../src/tools/kb.ts";
import { callTool, toolNamed, type KbNodeTransport, type ToolCtx } from "../src/tools/registry.ts";
import { colOf } from "../src/turn.ts";
import { w1dHome } from "./w1d-helpers.ts";

const execFileAsync = promisify(execFile);
const KB_CLI_PATH = fileURLToPath(new URL("../../kb/src/cli.ts", import.meta.url));
const CLIENT: DispatchCaller = { device_id: "dev_w0_sec", role: "client" };

registerKbTools();

let seq = 0;
function makeReq(
  method: Req["method"],
  path: string,
  opts: { query?: Record<string, string>; body?: unknown; client_op_id?: string } = {},
): Req {
  seq += 1;
  return {
    t: "req",
    id: seq,
    method,
    path,
    ...(opts.query ? { query: opts.query } : {}),
    ...(opts.body !== undefined ? { body: opts.body } : {}),
    ...(opts.client_op_id ? { client_op_id: opts.client_op_id } : {}),
  };
}

function makeToolCtx(db: Db, h: Home, src: string, lane: string, kbNodes: KbNodeTransport): ToolCtx {
  const run_id = `r_w0_sec_${++seq}`;
  db.run(
    "INSERT INTO runs(id, lane, session_key, role, tier, status, started) VALUES (?, ?, ?, 'main', 'chat', 'running', ?)",
    run_id,
    lane,
    lane,
    Date.now(),
  );
  return {
    db,
    h,
    run_id,
    lane,
    src,
    col: colOf(src),
    turn: { channel: "client", surface: "client", src },
    kbNodes,
    replies: 0,
  };
}

async function seedRealKb(h: Home): Promise<{ cfgPath: string; dbPath: string }> {
  const workDir = join(h.root, "mounts", "work-docs");
  const privDir = join(h.root, "mounts", "priv-docs");
  const dataDir = join(h.root, "kb");
  mkdirSync(workDir, { recursive: true });
  mkdirSync(privDir, { recursive: true });
  mkdirSync(dataDir, { recursive: true });

  writeFileSync(
    join(workDir, "work-plan.md"),
    [
      "# Aurora Platform Plan",
      "Date: 2026-12-01",
      "",
      "## Architecture",
      "- **Sentinel Work Token**: SENTINEL_WORK_01 belongs to the work domain.",
    ].join("\n"),
    "utf8",
  );
  writeFileSync(
    join(privDir, "private-notes.md"),
    [
      "# Personal Diary",
      "Date: 2026-12-01",
      "",
      "## Reflections",
      "- **Sentinel Private Token**: SENTINEL_PRIV_01 must never leak into work queries.",
    ].join("\n"),
    "utf8",
  );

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
    seedEntities: [
      {
        id: "ent:repo:aurora",
        kind: "repo",
        domain: "work:main",
        name: "AuroraGateway",
        summary: "Aurora gateway workspace repository",
      },
    ],
    routingRules: {
      defaultWorkDomain: "work:main",
      domainLabels: {
        "work:main": "Work",
        "study:personal": "Personal",
      },
    },
    repoRoots: [],
    wikiMounts: [],
    folderMounts: [
      {
        id: "work-docs",
        path: workDir,
        domain: "work:main",
        category: "office_doc",
        maxDepth: 2,
        extensions: [".md"],
      },
      {
        id: "priv-docs",
        path: privDir,
        domain: "study:personal",
        category: "office_doc",
        maxDepth: 2,
        extensions: [".md"],
      },
    ],
    agentLogSources: [],
    onlineSources: [],
  };
  writeFileSync(cfgPath, JSON.stringify(cfg, null, 2), "utf8");

  await execFileAsync(process.execPath, [KB_CLI_PATH, "--config", cfgPath, "ingest", "--skip-online"], {
    env: { ...process.env, UNTREAD_KB_CONFIG: cfgPath },
    timeout: 30_000,
  });

  // Seed deterministic claims across every status directly into the ingested kb.sqlite
  const rawKb = new DatabaseSync(dbPath);
  try {
    const ins = rawKb.prepare(`
      INSERT INTO claims(claim_key, domain, entity_id, topic, text, status, doc_date, sensitivity)
      VALUES (?, 'work:main', ?, ?, ?, ?, ?, 'public_work')
    `);
    ins.run("gov:c1", "ent:repo:aurora", "Transport Layer", "Keep ut.db and kb.sqlite physically separate", "active", "2026-12-01");
    ins.run("gov:c2", "ent:repo:aurora", "CORS Policy", "Inspector must reject cross-origin requests", "disputed", "2026-12-02");
    ins.run("gov:c3", "ent:repo:aurora", "Legacy Endpoint", "Local /api/open exec endpoint is rejected", "rejected", "2026-12-03");
    ins.run("gov:c4", "ent:repo:aurora", "Mount Domain", "Replaced bare personal with study:personal", "superseded", "2026-12-04");
    ins.run("gov:c5", "ent:repo:aurora", "Draft Hypothesis", "Evaluate incremental wiki compiler", "hypothesis", "2026-12-05");
  } finally {
    rawKb.close();
  }

  return { cfgPath, dbPath };
}

test("Wave 0-B: personal mount (study:personal) is isolated from work threads and work_only lanes", async () => {
  const h = await w1dHome("w0-sec-priv");
  const db = openDb(h.db);
  const { cfgPath, dbPath } = await seedRealKb(h);
  const transport = createLocalKbTransport({
    homeRoot: h.root,
    configPath: cfgPath,
    allowHostConfig: false,
    env: {},
  });

  try {
    // Verify ingested SQLite row sensitivity directly
    const ro = new DatabaseSync(dbPath, { readOnly: true });
    try {
      const privRow = ro
        .prepare("SELECT domain, sensitivity FROM artifacts WHERE uri LIKE '%private-notes.md'")
        .get() as { domain: string; sensitivity: string } | undefined;
      assert.equal(privRow?.domain, "study:personal");
      assert.equal(privRow?.sensitivity, "private_self");
    } finally {
      ro.close();
    }

    // Seed an explicit work thread in ut.db
    const now = Date.now();
    db.run(
      "INSERT INTO threads(id, lane, kind, domain, title, created_at, last_item_at) VALUES ('th_work', 'console:t:th_work', 'general', 'work', 'Work Thread', ?, ?)",
      now,
      now,
    );

    const kbSearch = toolNamed("kb_search")!;

    // 1) Work thread (`non_sensitive` scope): personal sentinel MUST NOT leak; work sentinel hits
    const workCtx = makeToolCtx(db, h, "owner@client", "console:t:th_work", transport);
    const workPrivSearch = await callTool(kbSearch, { query: "SENTINEL_PRIV_01" }, workCtx);
    assert.equal(workPrivSearch.includes("SENTINEL_PRIV_01"), false, "work thread must never receive personal mount content");
    assert.match(workPrivSearch, /hits="0"/);

    const workOkSearch = await callTool(kbSearch, { query: "SENTINEL_WORK_01" }, workCtx);
    assert.ok(workOkSearch.includes("SENTINEL_WORK_01"), "work thread must still find work:main documents");

    // 2) System / scheduled job lane (`work_only` scope): personal sentinel MUST NOT leak; work sentinel hits
    const sysCtx = makeToolCtx(db, h, "job@morning", "console:main", transport);
    const sysPrivSearch = await callTool(kbSearch, { query: "SENTINEL_PRIV_01" }, sysCtx);
    assert.equal(sysPrivSearch.includes("SENTINEL_PRIV_01"), false, "work_only lane must never receive personal mount content");
    assert.match(sysPrivSearch, /hits="0"/);

    const sysOkSearch = await callTool(kbSearch, { query: "SENTINEL_WORK_01" }, sysCtx);
    assert.ok(sysOkSearch.includes("SENTINEL_WORK_01"), "work_only lane must find work:main documents");

    // 3) Owner personal lane (`owner` scope): personal sentinel IS visible to owner
    const ownerCtx = makeToolCtx(db, h, "owner@client", "console:main", transport);
    const ownerPrivSearch = await callTool(kbSearch, { query: "SENTINEL_PRIV_01" }, ownerCtx);
    assert.ok(ownerPrivSearch.includes("SENTINEL_PRIV_01"), "owner personal lane must be able to read study:personal mount");
  } finally {
    transport.close();
    db.close();
    useConfigDir(undefined);
    rmSync(h.root, { recursive: true, force: true });
  }
});

test("Wave 0-B: kb-board and kb-query return real governance claims, topic filters, and browse targets from kb.sqlite", async () => {
  const h = await w1dHome("w0-sec-gov");
  const db = openDb(h.db);
  const { cfgPath } = await seedRealKb(h);
  const transport = createLocalKbTransport({
    homeRoot: h.root,
    configPath: cfgPath,
    allowHostConfig: false,
    env: {},
  });

  try {
    const api = createApi({ db, blobs: h.blobs, home: h, hubSha: () => "sha", kbNodes: transport });

    // 1) GET /api/v1/memory/kb-board without filters returns ALL 5 statuses (not 0 from status="all" bug)
    const boardRes = await api.dispatch(makeReq("GET", "/api/v1/memory/kb-board"), CLIENT);
    assert.equal(boardRes.status, 200);
    const board = KbBoardRes.parse(boardRes.body);
    assert.equal(board.connected, true);
    assert.equal(board.error, null);
    assert.ok(board.claims.length >= 5, `expected >= 5 real claims, got ${board.claims.length}`);
    assert.ok(board.claims.some((c) => c.topic === "Transport Layer" && c.stage === "active"));
    assert.ok(board.claims.some((c) => c.topic === "CORS Policy" && c.stage === "disputed"));
    assert.ok(board.claims.some((c) => c.topic === "Legacy Endpoint" && c.stage === "rejected"));
    assert.ok(board.claims.some((c) => c.topic === "Mount Domain" && c.stage === "superseded"));
    assert.ok(board.claims.some((c) => c.topic === "Draft Hypothesis" && c.stage === "inbox"));
    assert.ok((board.counts.active ?? 0) >= 1);
    assert.ok((board.counts.disputed ?? 0) >= 1);
    assert.ok((board.counts.rejected ?? 0) >= 1);
    assert.ok((board.counts.superseded ?? 0) >= 1);
    assert.ok((board.counts.inbox ?? 0) >= 1);

    // 2) Filtering kb-board by topic keyword and by entity display name works against real SQLite
    const topicRes = await api.dispatch(makeReq("GET", "/api/v1/memory/kb-board", { query: { q: "CORS Policy" } }), CLIENT);
    assert.equal(topicRes.status, 200);
    const topicBoard = KbBoardRes.parse(topicRes.body);
    assert.equal(topicBoard.claims.length, 1);
    assert.equal(topicBoard.claims[0]!.topic, "CORS Policy");

    const entNameRes = await api.dispatch(
      makeReq("GET", "/api/v1/memory/kb-board", { query: { q: "AuroraGateway" } }),
      CLIENT,
    );
    assert.equal(entNameRes.status, 200);
    const entNameBoard = KbBoardRes.parse(entNameRes.body);
    assert.ok(entNameBoard.claims.length >= 5, "searching by entity display name must keep entity-matched claims");

    // 3) Persisted governance stage move merges over live claim and filters by stage accurately
    const targetClaim = topicBoard.claims[0]!;
    const stageRes = await api.dispatch(
      makeReq("POST", "/api/v1/memory/kb-claim-stage", {
        client_op_id: "op_w0_gov_1",
        body: { claim_id: targetClaim.claim_id, entity_id: "ent:repo:aurora", stage: "verified", note: "locked" },
      }),
      CLIENT,
    );
    assert.equal(stageRes.status, 200);
    assert.equal(KbClaimGovernanceRes.parse(stageRes.body).stage, "verified");

    const verifiedRes = await api.dispatch(
      makeReq("GET", "/api/v1/memory/kb-board", { query: { stage: "verified" } }),
      CLIENT,
    );
    assert.equal(verifiedRes.status, 200);
    const verifiedBoard = KbBoardRes.parse(verifiedRes.body);
    assert.equal(verifiedBoard.claims.length, 1);
    assert.equal(verifiedBoard.claims[0]!.claim_id, targetClaim.claim_id);
    assert.equal(verifiedBoard.claims[0]!.stage, "verified");

    // 4) GET /api/v1/memory/kb-query forwards `topic` for kb_claims and `target` for kb_browse
    const claimsQueryRes = await api.dispatch(
      makeReq("GET", "/api/v1/memory/kb-query", {
        query: { tool: "kb_claims", status: "all", q: "CORS Policy" },
      }),
      CLIENT,
    );
    assert.equal(claimsQueryRes.status, 200);
    const claimsQuery = MemoryKbQueryRes.parse(claimsQueryRes.body);
    assert.equal(claimsQuery.ok, true);
    assert.equal(claimsQuery.hitCount, 1);
    assert.ok(claimsQuery.text?.includes("CORS Policy"));
    assert.equal(claimsQuery.text?.includes("Legacy Endpoint"), false, "topic filter must actually narrow kb_claims");

    const browseRes = await api.dispatch(
      makeReq("GET", "/api/v1/memory/kb-query", {
        query: { tool: "kb_browse", q: "ent:repo:aurora" },
      }),
      CLIENT,
    );
    assert.equal(browseRes.status, 200);
    const browse = MemoryKbQueryRes.parse(browseRes.body);
    assert.equal(browse.ok, true);
    assert.ok(browse.text?.includes("AuroraGateway"), "kb_browse must forward q as target");
  } finally {
    transport.close();
    db.close();
    useConfigDir(undefined);
    rmSync(h.root, { recursive: true, force: true });
  }
});
