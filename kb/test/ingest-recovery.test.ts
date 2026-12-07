import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, rmSync, unlinkSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { after, describe, it } from "node:test";
import {
  compactDb,
  dispatchKbTool,
  getKbStatus,
  getOverview,
  getRecentDocs,
  KB_TOOLS,
  loadKbConfig,
  openDb,
  openKb,
  queryClaims,
  runIngest,
  searchKb,
} from "../src/index.ts";
import { gz, ungz } from "../src/ingest/parse-binary.ts";
import type { KbConfig, KbToolName } from "../src/types.ts";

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

function buildFixture(prefix: string): {
  root: string;
  docsDir: string;
  dataDir: string;
  cfgPath: string;
  dbPath: string;
  mcpLogPath: string;
} {
  const root = makeTempDir(prefix);
  const docsDir = join(root, "docs");
  const dataDir = join(root, "data");
  mkdirSync(docsDir, { recursive: true });
  mkdirSync(dataDir, { recursive: true });

  const dbPath = join(dataDir, "kb.sqlite");
  const mcpLogPath = join(dataDir, "mcp-usage.jsonl");
  const cfgPath = join(root, "kb.json");
  const cfg: KbConfig = {
    dbPath,
    snapshotHtmlPath: join(dataDir, "inspector.html"),
    mcpLogPath,
    wikiViewDir: join(dataDir, "wiki-view"),
    sessionLookbackDays: 30,
    maxFileBytes: 5_000_000,
    excludePatterns: ["/(?:\\.git|node_modules)/"],
    seedEntities: [
      {
        id: "ent:org:polaris",
        kind: "org",
        domain: "work:main",
        name: "Polaris Labs",
        summary: "Synthetic test org",
        aliases: ["Polaris"],
      },
    ],
    routingRules: { defaultWorkDomain: "work:main", defaultWorkEntityId: "ent:org:polaris" },
    repoRoots: [],
    wikiMounts: [
      {
        id: "work-docs",
        path: docsDir,
        defaultDomain: "work:main",
        defaultEntityId: "ent:org:polaris",
        category: "wiki_note",
      },
    ],
    agentLogSources: [],
    onlineSources: [],
  };
  writeFileSync(cfgPath, JSON.stringify(cfg, null, 2), "utf8");
  return { root, docsDir, dataDir, cfgPath, dbPath, mcpLogPath };
}

describe("kb incremental runIngest, deduplication, parse_cache & compactDb consistency", () => {
  it("handles new, skipped, updated, duplicated, and vanished files incrementally", async () => {
    const { docsDir, cfgPath } = buildFixture("kb-inc-");

    const fileA = join(docsDir, "alpha.md");
    const fileB = join(docsDir, "beta.md");
    const fileC = join(docsDir, "gamma.md");
    const bodyShared =
      "# Shared Architecture Spec\nDate: 2026-06-01\n## 核心原则\n- **幂等增量索引**：文件内容未变化时跳过重新解析并保持 FTS5 索引一致，此段超过八十字以确保触发内容哈希去重检测机制。\n";

    writeFileSync(fileA, `${bodyShared}\nUnique token: ALPHA_ORIGINAL_701.\n`, "utf8");
    writeFileSync(
      fileB,
      "# Beta Storage Notes\nDate: 2026-06-02\n## 核心原则\n- **日志分离**：BETA_STABLE_702 保持不变用于验证 incrementalSkipped 命中。\n",
      "utf8",
    );
    writeFileSync(
      fileC,
      "# Gamma Ephemeral Doc\nGAMMA_VANISH_703 will be deleted in a later run and must be pruned cleanly.\n",
      "utf8",
    );

    const opened = openKb(cfgPath);
    try {
      // Run 1: initial ingest indexes all 3 new files
      const s1 = await runIngest(opened.db, opened.cfg, opened.kbRoot, { skipOnline: true });
      assert.equal(s1.artifacts, 3);
      assert.equal(s1.incrementalUpdated, 3);
      assert.equal(s1.incrementalSkipped, 0);
      assert.equal(s1.prunedVanished, 0);
      assert.equal(s1.duplicatesDetected, 0);
      assert.equal(searchKb(opened.db, "ALPHA_ORIGINAL_701", { scope: "work_only" }).hits.length, 1);
      assert.equal(searchKb(opened.db, "GAMMA_VANISH_703", { scope: "work_only" }).hits.length, 1);

      // Run 2: unchanged files are skipped (incrementalSkipped = 3, incrementalUpdated = 0)
      const s2 = await runIngest(opened.db, opened.cfg, opened.kbRoot, { skipOnline: true });
      assert.equal(s2.artifacts, 3);
      assert.equal(s2.incrementalSkipped, 3);
      assert.equal(s2.incrementalUpdated, 0);
      assert.equal(s2.prunedVanished, 0);

      // Run 3: modify fileA (new content + bumped mtime) & add fileD (duplicate of fileB's >80-char content)
      const future = new Date(Date.now() + 5_000);
      writeFileSync(
        fileA,
        "# Alpha Revised Spec\nDate: 2026-06-03\n## 核心原则\n- **增量更新**：ALPHA_REVISED_704 替换旧内容并重建 FTS5 索引。\n",
        "utf8",
      );
      utimesSync(fileA, future, future);

      const fileD = join(docsDir, "beta-copy.md");
      writeFileSync(
        fileD,
        "# Beta Storage Notes\nDate: 2026-06-02\n## 核心原则\n- **日志分离**：BETA_STABLE_702 保持不变用于验证 incrementalSkipped 命中。\n",
        "utf8",
      );

      const s3 = await runIngest(opened.db, opened.cfg, opened.kbRoot, { skipOnline: true });
      assert.equal(s3.artifacts, 4);
      assert.equal(s3.incrementalSkipped, 2, "fileB and fileC were untouched");
      assert.equal(s3.incrementalUpdated, 2, "fileA (modified) and fileD (new) were indexed");
      assert.equal(s3.duplicatesDetected, 1, "fileD duplicates fileB content sha256");

      // Old text from fileA must be gone from FTS5; revised text must be searchable
      assert.equal(searchKb(opened.db, "ALPHA_ORIGINAL_701", { scope: "work_only" }).hits.length, 0);
      assert.equal(searchKb(opened.db, "ALPHA_REVISED_704", { scope: "work_only" }).hits.length, 1);

      const dupRow = opened.db
        .prepare("SELECT duplicate_of FROM artifacts WHERE id = 'art:work-docs:beta-copy.md'")
        .get() as { duplicate_of: string | null } | undefined;
      assert.equal(dupRow?.duplicate_of, "art:work-docs:beta.md");

      // Run 4: delete fileC -> prunedVanished = 1, FTS5 and chunks cleaned up
      unlinkSync(fileC);
      const s4 = await runIngest(opened.db, opened.cfg, opened.kbRoot, { skipOnline: true });
      assert.equal(s4.prunedVanished, 1);
      assert.equal(s4.artifacts, 3);
      assert.equal(searchKb(opened.db, "GAMMA_VANISH_703", { scope: "work_only" }).hits.length, 0);
      const orphanChunks = opened.db
        .prepare("SELECT COUNT(*) AS n FROM chunks WHERE artifact_id = 'art:work-docs:gamma.md'")
        .get() as { n: number };
      assert.equal(Number(orphanChunks.n), 0);

      // Parse cache gzip roundtrip + legacy plain-text fallback
      const sampleText = "压缩缓存测试文本 ".repeat(80);
      const compressed = gz(sampleText);
      assert.ok(compressed && compressed.byteLength < Buffer.byteLength(sampleText, "utf8"));
      assert.equal(
        ungz({
          mtime: 1,
          bytes: 1,
          text: "",
          text_gz: compressed,
          headings_json: "[]",
          parse_status: "ok",
          parse_note: "",
        }),
        sampleText,
      );
      assert.equal(
        ungz({
          mtime: 1,
          bytes: 1,
          text: "legacy-plain-fallback",
          text_gz: null,
          headings_json: "[]",
          parse_status: "ok",
          parse_note: "",
        }),
        "legacy-plain-fallback",
      );
    } finally {
      opened.close();
    }
  });

  it("compactDb() preserves identical FTS5 search hits, claims, recent docs, overview, and status counts", async () => {
    const { docsDir, cfgPath } = buildFixture("kb-compact-");

    writeFileSync(
      join(docsDir, "service-a.md"),
      "# Service A Design\nDate: 2026-06-05\n## 核心原则\n- **连接复用**：Service A 使用 COMPACT_PROBE_ALPHA 长连接复用策略。\n",
      "utf8",
    );
    writeFileSync(
      join(docsDir, "service-b.md"),
      "# Service B Design\nDate: 2026-06-06\n## 核心原则\n- **超时熔断**：Service B 配置 COMPACT_PROBE_BETA 熔断保护与重试上限。\n",
      "utf8",
    );

    const opened = openKb(cfgPath);
    try {
      await runIngest(opened.db, opened.cfg, opened.kbRoot, { skipOnline: true });

      const beforeStatus = getKbStatus(opened.db);
      const beforeOverview = getOverview(opened.db, "work_only");
      const beforeRecent = getRecentDocs(opened.db, { days: 30, scope: "work_only" });
      const beforeClaims = queryClaims(opened.db, "", true, { scope: "work_only" });
      const beforeSearchAlpha = searchKb(opened.db, "COMPACT_PROBE_ALPHA 连接复用", { scope: "work_only" });
      const beforeSearchBeta = searchKb(opened.db, "COMPACT_PROBE_BETA 熔断保护", { scope: "work_only" });

      assert.equal(beforeSearchAlpha.hits.length, 1);
      assert.equal(beforeSearchBeta.hits.length, 1);

      compactDb(opened.db);

      const afterStatus = getKbStatus(opened.db);
      const afterOverview = getOverview(opened.db, "work_only");
      const afterRecent = getRecentDocs(opened.db, { days: 30, scope: "work_only" });
      const afterClaims = queryClaims(opened.db, "", true, { scope: "work_only" });
      const afterSearchAlpha = searchKb(opened.db, "COMPACT_PROBE_ALPHA 连接复用", { scope: "work_only" });
      const afterSearchBeta = searchKb(opened.db, "COMPACT_PROBE_BETA 熔断保护", { scope: "work_only" });

      assert.deepEqual(afterStatus, beforeStatus);
      assert.deepEqual(afterOverview.domains, beforeOverview.domains);
      assert.deepEqual(
        afterRecent.rows.map((r) => r.id),
        beforeRecent.rows.map((r) => r.id),
      );
      assert.deepEqual(
        afterClaims.map((c) => `${c.topic}:${c.text}`),
        beforeClaims.map((c) => `${c.topic}:${c.text}`),
      );
      assert.deepEqual(
        afterSearchAlpha.hits.map((h) => ({ id: h.artifact_id, cid: h.chunk_id, score: h.score })),
        beforeSearchAlpha.hits.map((h) => ({ id: h.artifact_id, cid: h.chunk_id, score: h.score })),
      );
      assert.deepEqual(
        afterSearchBeta.hits.map((h) => ({ id: h.artifact_id, cid: h.chunk_id, score: h.score })),
        beforeSearchBeta.hits.map((h) => ({ id: h.artifact_id, cid: h.chunk_id, score: h.score })),
      );
    } finally {
      opened.close();
    }
  });
});

describe("kb read-only concurrent queries & fault tolerance (empty DB, missing tables, malformed config)", () => {
  it("supports concurrent read-only handles (readOnly: true + PRAGMA query_only = ON) across getKbStatus & all 11 tools without writing mcp_calls", async () => {
    const { docsDir, cfgPath, dbPath, mcpLogPath } = buildFixture("kb-ro-conc-");

    writeFileSync(
      join(docsDir, "concurrent.md"),
      "# Concurrent Read Spec\nDate: 2026-06-10\n## 核心原则\n- **并发只读**：READONLY_CONCURRENT_TOKEN_801 支持多句柄无锁并发查询。\n",
      "utf8",
    );

    const opened = openKb(cfgPath);
    await runIngest(opened.db, opened.cfg, opened.kbRoot, { skipOnline: true });
    opened.close();

    const artId = "art:work-docs:concurrent.md";
    const toolCalls: [KbToolName, Record<string, unknown>][] = [
      ["kb_overview", {}],
      ["kb_recent", { days: 30 }],
      ["kb_timeline", { limit: 20 }],
      ["kb_browse", { target: "ent:org:polaris" }],
      ["kb_search", { query: "READONLY_CONCURRENT_TOKEN_801" }],
      ["kb_outline", { artifact_id: artId }],
      ["kb_read_chunk", { artifact_id: artId }],
      ["kb_claims", { topic: "并发只读" }],
      ["kb_people", {}],
      ["kb_views", {}],
      ["kb_evidence_bundle", { entity_id: "ent:org:polaris" }],
    ];
    assert.equal(toolCalls.length, KB_TOOLS.length);

    // Open multiple concurrent read-only connections and dispatch interleaved status + tool calls
    const workers = Array.from({ length: 6 }, (_, workerIdx) =>
      Promise.resolve().then(() => {
        const ro = new DatabaseSync(dbPath, { readOnly: true });
        try {
          ro.exec("PRAGMA busy_timeout = 2500; PRAGMA query_only = ON;");
          const st = getKbStatus(ro);
          assert.equal(st.ready, true);
          assert.equal(st.artifacts, 1);

          for (const [tool, args] of toolCalls) {
            // Test both explicit readOnly: true AND default (where recordTrace catches readonly error safely)
            const res = dispatchKbTool(ro, tool, args, {
              scope: workerIdx % 2 === 0 ? "work_only" : "owner",
              client: `ro-worker-${workerIdx}`,
              logPath: mcpLogPath,
              readOnly: true,
            });
            assert.equal(res.ok, true, `worker ${workerIdx} ${tool} failed: ${res.error}`);
            assert.ok(res.text.length > 0);
          }

          // Even if a caller omits readOnly: true on a query_only DB, dispatchKbTool must not crash
          const fallbackRes = dispatchKbTool(
            ro,
            "kb_search",
            { query: "READONLY_CONCURRENT_TOKEN_801" },
            { scope: "work_only", client: `ro-omit-${workerIdx}` },
          );
          assert.equal(fallbackRes.ok, true);
          assert.equal(fallbackRes.hitCount, 1);
        } finally {
          ro.close();
        }
      }),
    );

    await Promise.all(workers);

    // Verify ZERO rows were written to mcp_calls and no jsonl log file was created
    const verifyRo = new DatabaseSync(dbPath, { readOnly: true });
    try {
      const nCalls = Number((verifyRo.prepare("SELECT COUNT(*) AS n FROM mcp_calls").get() as { n: number }).n);
      assert.equal(nCalls, 0, "read-only queries must never write rows into mcp_calls");
    } finally {
      verifyRo.close();
    }
    assert.equal(existsSync(mcpLogPath), false, "readOnly: true must never create mcpLogPath file");
  });

  it("handles empty DB, missing-table DB, and malformed config cleanly with ready: false or predictable errors", () => {
    const dir = makeTempDir("kb-fault-");

    // 1. Empty initialized DB -> getKbStatus returns ready: false; all 10 tools succeed with 0 hits
    const emptyDbPath = join(dir, "empty.sqlite");
    const emptyDb = openDb(emptyDbPath);
    try {
      const st = getKbStatus(emptyDb);
      assert.equal(st.ready, false);
      assert.equal(st.artifacts, 0);
      assert.equal(st.entities, 0);
      assert.equal(st.claims, 0);
      assert.equal(st.events, 0);
      assert.equal(st.views, 0);

      for (const tool of KB_TOOLS) {
        const res = dispatchKbTool(
          emptyDb,
          tool,
          tool === "kb_search"
            ? { query: "anything" }
            : tool === "kb_browse"
              ? { target: "work:main" }
              : tool === "kb_outline" || tool === "kb_read_chunk"
                ? { artifact_id: "art:none" }
                : tool === "kb_claims"
                  ? { topic: "none" }
                  : tool === "kb_evidence_bundle"
                    ? { entity_id: "ent:none" }
                    : {},
          { scope: "work_only", readOnly: true },
        );
        assert.equal(res.ok, true, `empty DB ${tool} should not crash: ${res.error}`);
        assert.equal(res.hitCount, 0);
      }
    } finally {
      emptyDb.close();
    }

    // 2. Missing tables DB (raw sqlite without initSchema) -> getKbStatus returns ready: false; dispatchKbTool returns ok: false with clear error
    const rawDbPath = join(dir, "no-tables.sqlite");
    const rawWriter = new DatabaseSync(rawDbPath);
    rawWriter.exec("CREATE TABLE dummy(id INTEGER PRIMARY KEY);");
    rawWriter.close();

    const rawRo = new DatabaseSync(rawDbPath, { readOnly: true });
    try {
      rawRo.exec("PRAGMA query_only = ON;");
      const st = getKbStatus(rawRo);
      assert.equal(st.ready, false);
      assert.equal(st.artifacts, 0);

      const srch = dispatchKbTool(rawRo, "kb_search", { query: "hello" }, { scope: "work_only", readOnly: true });
      assert.equal(srch.ok, false);
      assert.match(srch.error ?? "", /no such table/i);

      const ov = dispatchKbTool(rawRo, "kb_overview", {}, { scope: "work_only", readOnly: true });
      assert.equal(ov.ok, false);
      assert.match(ov.error ?? "", /no such table/i);
    } finally {
      rawRo.close();
    }

    // 3. Malformed config files -> predictable SyntaxError / Error, never uncaught TypeError
    const brokenJsonPath = join(dir, "broken.json");
    writeFileSync(brokenJsonPath, "{ not valid json", "utf8");
    assert.throws(() => loadKbConfig(brokenJsonPath), SyntaxError);

    const nullJsonPath = join(dir, "null.json");
    writeFileSync(nullJsonPath, "null", "utf8");
    assert.throws(() => loadKbConfig(nullJsonPath), /Invalid KB config/);

    const arrayJsonPath = join(dir, "array.json");
    writeFileSync(arrayJsonPath, "[1, 2, 3]", "utf8");
    assert.throws(() => loadKbConfig(arrayJsonPath), /Invalid KB config/);

    const missingCfgPath = join(dir, "missing-kb.json");
    assert.equal(loadKbConfig(missingCfgPath), null);
    assert.throws(() => openKb(missingCfgPath), /KB config not found/);
  });
});
