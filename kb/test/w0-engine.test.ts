// Wave 0-C regression tests: KB SQLite Engine Bleeding Control.
// Covers:
// 1. Cross-process SQLite ingest_lease CAS lock, dead-PID reclaim, concurrent contention, & SIGSTOP preemption fencing.
// 2. 3-phase atomic commit (no split tx during binary extraction), completedScopes-only pruning, & 30% mass-prune circuit breaker.
// 3. Short-lived read-only SQLite handles (MCP / Node / Hub), WAL 64 MiB limit, Phase 3 maintenance, compact CLI (WAL -> 0B),
//    and SQLITE_READONLY_RECOVERY (264) crash recovery via recoverDb / cli recover.
// 4. Legacy wiki-view/ disabled by default (opt-in via enableLegacyWikiView).
// 5. Bounded retryOcr (capped attempts + backoff) and collision-free Codex session IDs.
import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, statSync, unlinkSync, utimesSync, writeFileSync } from "node:fs";
import { hostname, tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { after, describe, it } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import {
  acquireIngestLease,
  compactDb,
  IngestLeaseBusyError,
  KbReadOnlyRecoveryError,
  openDb,
  openKb,
  recoverDb,
  releaseIngestLease,
  renewIngestLease,
  runIngest,
  runPostIngestMaintenance,
  searchKb,
  SQLITE_READONLY_RECOVERY,
  startLocalWatchers,
  WAL_JOURNAL_SIZE_LIMIT_BYTES,
  withReadOnlyDb,
} from "../src/index.ts";
import { formatOcrRetryNote, shouldRetryOcr } from "../src/ingest/files.ts";
import { sessionArtifactId } from "../src/ingest/sources/sessions.ts";
import type { KbConfig } from "../src/types.ts";

const execFileAsync = promisify(execFile);
const KB_CLI_PATH = fileURLToPath(new URL("../src/cli.ts", import.meta.url));
const KB_INDEX_URL = new URL("../src/index.ts", import.meta.url).href;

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

function makeConfig(root: string, overrides: Partial<KbConfig> = {}): { cfgPath: string; cfg: KbConfig; docsDir: string; dataDir: string } {
  const docsDir = join(root, "docs");
  const dataDir = join(root, "data");
  mkdirSync(docsDir, { recursive: true });
  mkdirSync(dataDir, { recursive: true });
  const cfgPath = join(root, "kb.json");
  const cfg: KbConfig = {
    dbPath: join(dataDir, "kb.sqlite"),
    snapshotHtmlPath: join(dataDir, "snapshot.html"),
    mcpLogPath: join(dataDir, "mcp.jsonl"),
    wikiViewDir: join(dataDir, "wiki-view"),
    sessionLookbackDays: 30,
    maxFileBytes: 5_000_000,
    excludePatterns: ["/(?:\\.git|node_modules)/"],
    routingRules: { defaultWorkDomain: "work:main" },
    repoRoots: [],
    wikiMounts: [{ id: "docs", path: docsDir, defaultDomain: "work:main", category: "wiki_note" }],
    agentLogSources: [],
    onlineSources: [],
    ...overrides,
  };
  writeFileSync(cfgPath, JSON.stringify(cfg, null, 2), "utf8");
  return { cfgPath, cfg, docsDir, dataDir };
}

describe("W0-C.1: SQLite ingest_lease CAS lock, contention, dead-PID reclaim & SIGSTOP fencing", () => {
  it("enforces atomic CAS acquire, reclaims dead local PID or expired lease, and prevents stale holder from deleting new lock", () => {
    const dir = makeTempDir("kb-lease-unit-");
    const db = openDb(join(dir, "kb.sqlite"));
    try {
      const now = 1_700_000_000_000;
      const a1 = acquireIngestLease(db, "run_1", { ttlMs: 10_000, pid: process.pid, host: hostname(), nowMs: now });
      assert.equal(a1.acquired, true);
      if (!a1.acquired) throw new Error("unreachable");
      assert.equal(a1.lease.epoch, 1);

      // Active lease blocks second writer
      const a2 = acquireIngestLease(db, "run_2", { ttlMs: 10_000, pid: process.pid, host: hostname(), nowMs: now + 1000 });
      assert.equal(a2.acquired, false);
      if (a2.acquired) throw new Error("unreachable");
      assert.equal(a2.holder.ownerRunId, "run_1");
      assert.equal(a2.holder.epoch, 1);

      // Expired lease (now > lease_until) is reclaimed cleanly with monotonic epoch++
      const a3 = acquireIngestLease(db, "run_3", { ttlMs: 10_000, pid: process.pid, host: hostname(), nowMs: now + 15_000 });
      assert.equal(a3.acquired, true);
      if (!a3.acquired) throw new Error("unreachable");
      assert.equal(a3.lease.epoch, 2);

      // Renewing succeeds for current owner and fails for preempted holder
      assert.equal(renewIngestLease(db, a3.lease, 10_000, now + 15_500), true);
      assert.equal(renewIngestLease(db, a1.lease, 10_000, now + 15_500), false);

      // Zero-TOCTOU release: stale holder run_1 (epoch 1) CANNOT delete run_3's lock (epoch 2)
      assert.equal(releaseIngestLease(db, a1.lease), false);
      const stillHeld = acquireIngestLease(db, "run_4", { ttlMs: 10_000, pid: process.pid, host: hostname(), nowMs: now + 16_000 });
      assert.equal(stillHeld.acquired, false);

      // Dead same-host PID is reclaimed immediately even before lease_until expires
      db.prepare("UPDATE ingest_lease SET owner_pid = 99999999, owner_host = ?, lease_until = ? WHERE id = 1").run(
        hostname(),
        now + 999_999,
      );
      const aDead = acquireIngestLease(db, "run_5", { ttlMs: 10_000, pid: process.pid, host: hostname(), nowMs: now + 17_000 });
      assert.equal(aDead.acquired, true);
      if (!aDead.acquired) throw new Error("unreachable");
      assert.equal(aDead.lease.epoch, 3);
      assert.equal(releaseIngestLease(db, aDead.lease), true);
    } finally {
      db.close();
    }
  });

  it("concurrent ingest across two separate DB connections rejects contender with IngestLeaseBusyError, prunedVanished === 0, zero data loss", async () => {
    const root = makeTempDir("kb-lease-conc-");
    const slowPlugin = join(root, "slow-plugin.mjs");
    writeFileSync(
      slowPlugin,
      `await new Promise((r) => setTimeout(r, 250));\nprocess.stdout.write(JSON.stringify({ id: "c1", title: "Online C1", domain: "work:main", sensitivity: "public_work", text: "CONC_ONLINE_1", ts: Date.now() }) + "\\n");\n`,
      "utf8",
    );
    const { cfgPath, docsDir } = makeConfig(root, {
      onlineSources: [{ id: "slow", name: "Slow", script: slowPlugin, enabled: true, timeoutMs: 5000 }],
    });
    for (let i = 1; i <= 5; i++) {
      writeFileSync(join(docsDir, `doc-${i}.md`), `# Doc ${i}\nLEASE_CONC_DOC_${i}\n`, "utf8");
    }

    const seed = openKb(cfgPath);
    const s0 = await runIngest(seed.db, seed.cfg, seed.kbRoot);
    assert.equal(s0.artifacts, 6);
    seed.close();

    // Open two independent connections simulating two processes
    const c1 = openKb(cfgPath);
    const c2 = openKb(cfgPath);
    try {
      const p1 = runIngest(c1.db, c1.cfg, c1.kbRoot);
      await new Promise((r) => setTimeout(r, 40));
      await assert.rejects(() => runIngest(c2.db, c2.cfg, c2.kbRoot), IngestLeaseBusyError);

      const st1 = await p1;
      assert.equal(st1.prunedVanished, 0);
      assert.equal(st1.artifacts, 6);

      // Lease is cleanly released after p1 finishes
      const st2 = await runIngest(c2.db, c2.cfg, c2.kbRoot);
      assert.equal(st2.prunedVanished, 0);
      assert.equal(st2.artifacts, 6);
    } finally {
      c1.close();
      c2.close();
    }
  });

  it("SIGSTOP lease preemption: W2 reclaims expired lease with prunedVanished === 0; resumed W1 aborts via epoch fencing without deleting W3's lock", async () => {
    const root = makeTempDir("kb-sigstop-");
    const readyFile = join(root, "w1-in-phase1");
    const slowPlugin = join(root, "signal-plugin.mjs");
    writeFileSync(
      slowPlugin,
      [
        `import { writeFileSync } from "node:fs";`,
        `writeFileSync(${JSON.stringify(readyFile)}, "ready");`,
        `await new Promise((r) => setTimeout(r, 500));`,
        `process.stdout.write(JSON.stringify({ id: "s1", title: "Sigstop Online", domain: "work:main", sensitivity: "public_work", text: "SIGSTOP_ONLINE_OK", ts: Date.now() }) + "\\n");`,
      ].join("\n"),
      "utf8",
    );
    const { cfgPath, cfg, docsDir } = makeConfig(root, {
      onlineSources: [{ id: "sig", name: "Sig", script: slowPlugin, enabled: true, timeoutMs: 10_000 }],
    });
    for (let i = 1; i <= 5; i++) {
      writeFileSync(join(docsDir, `doc-${i}.md`), `# Doc ${i}\nSIGSTOP_DOC_${i}\n`, "utf8");
    }

    // Seed initial 6 artifacts
    const seed = openKb(cfgPath);
    const s0 = await runIngest(seed.db, seed.cfg, seed.kbRoot);
    assert.equal(s0.artifacts, 6);
    seed.close();
    rmSync(readyFile, { force: true });

    // Worker 1 script running in a separate OS process with short TTL (450ms) so test finishes quickly
    const w1Script = [
      `import { openKb, runIngest, IngestLeaseLostError } from ${JSON.stringify(KB_INDEX_URL)};`,
      `const opened = openKb(${JSON.stringify(cfgPath)});`,
      `try {`,
      `  await runIngest(opened.db, opened.cfg, opened.kbRoot, { leaseTtlMs: 450, heartbeatIntervalMs: 120 });`,
      `  process.stdout.write("W1_COMMITTED\\n");`,
      `} catch (e) {`,
      `  if (e instanceof IngestLeaseLostError || e?.code === "INGEST_LEASE_LOST") {`,
      `    process.stdout.write("W1_LEASE_LOST\\n");`,
      `  } else {`,
      `    process.stderr.write(String(e?.stack || e) + "\\n");`,
      `    process.exitCode = 1;`,
      `  }`,
      `} finally {`,
      `  opened.close();`,
      `}`,
    ].join("\n");

    const w1 = spawn(process.execPath, ["--input-type=module", "-e", w1Script], {
      stdio: ["ignore", "pipe", "pipe"],
    });
    let w1Out = "";
    let w1Err = "";
    w1.stdout?.on("data", (c: Buffer) => { w1Out += c.toString("utf8"); });
    w1.stderr?.on("data", (c: Buffer) => { w1Err += c.toString("utf8"); });
    const w1Done = new Promise<number | null>((resolve) => w1.once("close", resolve));

    const w2 = openKb(cfgPath);
    let w3Lease: ReturnType<typeof acquireIngestLease> | null = null;
    try {
      // Wait for Worker 1 to acquire lease and enter Phase 1 (plugin wrote readyFile)
      const deadline = Date.now() + 5000;
      while (!existsSync(readyFile) && Date.now() < deadline) {
        await new Promise((r) => setTimeout(r, 15));
      }
      assert.equal(existsSync(readyFile), true, `W1 did not enter Phase 1; stderr=${w1Err}`);

      // Freeze Worker 1 with SIGSTOP so its heartbeat halts and lease expires
      w1.kill("SIGSTOP");
      await new Promise((r) => setTimeout(r, 600));

      // Worker 2 steals expired lease, completes cleanly with prunedVanished === 0
      const s2 = await runIngest(w2.db, w2.cfg, w2.kbRoot, { skipOnline: true, leaseTtlMs: 10_000 });
      assert.equal(s2.prunedVanished, 0, "W2 must not prune any artifacts after lease preemption");
      assert.equal(s2.artifacts, 6);

      // Acquire a fresh lease W3 BEFORE resuming W1 to prove W1's finally NEVER clears W3's lock
      w3Lease = acquireIngestLease(w2.db, "run_w3_guard", { ttlMs: 30_000 });
      assert.equal(w3Lease.acquired, true);
      const w3Epoch = w3Lease.acquired ? w3Lease.lease.epoch : -1;

      // Resume W1 -> W1 must hit epoch fencing, rollback cleanly, exit with W1_LEASE_LOST, and preserve W3's lock
      w1.kill("SIGCONT");
      const code = await Promise.race([
        w1Done,
        new Promise<null>((_, rej) => setTimeout(() => rej(new Error("W1 did not exit after SIGCONT")), 5000)),
      ]);
      assert.equal(code, 0, `W1 stderr: ${w1Err}`);
      assert.match(w1Out, /W1_LEASE_LOST/, `expected W1_LEASE_LOST, got stdout=${w1Out} stderr=${w1Err}`);

      const leaseRow = w2.db.prepare("SELECT owner_run_id, epoch FROM ingest_lease WHERE id = 1").get() as {
        owner_run_id: string;
        epoch: number;
      };
      assert.equal(leaseRow.owner_run_id, "run_w3_guard", "W1 must NOT clear W3's lease on exit");
      assert.equal(leaseRow.epoch, w3Epoch);

      const artCount = Number((w2.db.prepare("SELECT COUNT(*) AS n FROM artifacts").get() as { n: number }).n);
      assert.equal(artCount, 6, "all 6 artifacts must remain intact");
      assert.equal(cfg.dbPath, w2.cfg.dbPath);
    } finally {
      try { w1.kill("SIGCONT"); } catch { /* ignore */ }
      try { w1.kill("SIGKILL"); } catch { /* ignore */ }
      if (w3Lease?.acquired) {
        try { releaseIngestLease(w2.db, w3Lease.lease); } catch { /* ignore */ }
      }
      w2.close();
    }
  });

  it("skips Phase 3 wiki-view, meta overwrite, and maintenance cleanly if lease is preempted after Phase 2", async () => {
    const root = makeTempDir("kb-phase3-lease-");
    const { cfgPath, cfg, docsDir } = makeConfig(root);
    writeFileSync(join(docsDir, "doc.md"), "# Doc\nPHASE3_LEASE_GUARD_TOKEN\n", "utf8");

    const opened = openKb(cfgPath);
    try {
      // Seed an expired orphan parse_cache row that Phase 3 maintenance would prune if it ran
      const oldTs = Date.now() - 20 * 86_400_000;
      opened.db
        .prepare(
          "INSERT OR REPLACE INTO parse_cache(uri, mtime, bytes, text, text_gz, headings_json, parse_status, parse_note, cached_at) VALUES (?, 1, 10, '', NULL, '[]', 'ok', '', ?)",
        )
        .run("/tmp/fictional/phase3-orphan.pdf", oldTs);

      // Simulate another writer preempting the lease right as Phase 2 writes last_stats before Phase 3 begins
      opened.db.exec(`
        CREATE TEMP TRIGGER preempt_after_phase2
        AFTER INSERT ON meta
        WHEN NEW.key = 'last_stats'
        BEGIN
          UPDATE ingest_lease
          SET owner_run_id = 'run_preempt_other', epoch = epoch + 1, lease_until = lease_until + 60000
          WHERE id = 1;
        END;
      `);

      const stats = await runIngest(opened.db, opened.cfg, opened.kbRoot, {
        skipOnline: true,
        enableLegacyWikiView: true,
      });

      assert.equal(stats.artifacts, 1);
      assert.equal(stats.wikiViewCommit, "pending", "Phase 3 must skip wiki-view when lease was preempted");
      assert.equal(existsSync(cfg.wikiViewDir!), false, "wiki-view directory must not be written without lease");

      const cacheStillThere = opened.db
        .prepare("SELECT uri FROM parse_cache WHERE uri = ?")
        .get("/tmp/fictional/phase3-orphan.pdf") as { uri: string } | undefined;
      assert.ok(cacheStillThere, "Phase 3 maintenance must be skipped when lease was preempted");

      const leaseRow = opened.db
        .prepare("SELECT owner_run_id FROM ingest_lease WHERE id = 1")
        .get() as { owner_run_id: string };
      assert.equal(leaseRow.owner_run_id, "run_preempt_other", "finally must preserve preempting writer's lease");
    } finally {
      opened.close();
    }
  });
});

describe("W0-C.2: completedScopes fail-closed pruning, 30% mass-prune circuit breaker & atomic Phase 2", () => {
  it("preserves all rows when a mount root is missing or an online source times out, and trips the 30% circuit breaker when >30% vanish", async () => {
    const root = makeTempDir("kb-prune-guard-");
    const onlineFlag = join(root, "online-mode.txt");
    writeFileSync(onlineFlag, "ok", "utf8");
    const onlineScript = join(root, "flaky-online.mjs");
    writeFileSync(
      onlineScript,
      [
        `import { readFileSync } from "node:fs";`,
        `const mode = readFileSync(${JSON.stringify(onlineFlag)}, "utf8").trim();`,
        `if (mode === "timeout") { await new Promise((r) => setTimeout(r, 5000)); }`,
        `if (mode === "empty") { process.exit(0); }`,
        `for (let i = 1; i <= 4; i++) {`,
        `  process.stdout.write(JSON.stringify({ id: "on:" + i, title: "Online Doc " + i, domain: "work:main", sensitivity: "public_work", text: "ONLINE_BODY_" + i, ts: Date.now() }) + "\\n");`,
        `}`,
      ].join("\n"),
      "utf8",
    );

    const { cfgPath, docsDir } = makeConfig(root, {
      onlineSources: [{ id: "flaky", name: "Flaky", script: onlineScript, enabled: true, timeoutMs: 250 }],
    });
    for (let i = 1; i <= 10; i++) {
      writeFileSync(join(docsDir, `doc-${String(i).padStart(2, "0")}.md`), `# Doc ${i}\nPRUNE_GUARD_DOC_${i}\n`, "utf8");
    }

    const opened = openKb(cfgPath);
    try {
      // Run 1: 10 local docs + 4 online docs = 14 artifacts
      const s1 = await runIngest(opened.db, opened.cfg, opened.kbRoot);
      assert.equal(s1.artifacts, 14);
      assert.equal(s1.prunedVanished, 0);
      assert.deepEqual(s1.pruneCircuitBreakers, []);

      // Run 2: Temporarily move mount root away + online timeout -> BOTH scopes fail-closed -> 0 pruned!
      const movedDocs = join(root, "docs-unmounted");
      renameSync(docsDir, movedDocs);
      writeFileSync(onlineFlag, "timeout", "utf8");
      const s2 = await runIngest(opened.db, opened.cfg, opened.kbRoot);
      assert.equal(s2.prunedVanished, 0, "missing mount & timed-out online source must preserve 100% of rows");
      assert.equal(s2.artifacts, 14);

      // Restore mount root & make online return silent empty (exit 0, 0 items -> 100% vanished -> trips 30% breaker!)
      renameSync(movedDocs, docsDir);
      writeFileSync(onlineFlag, "empty", "utf8");
      const sEmptyOnline = await runIngest(opened.db, opened.cfg, opened.kbRoot);
      assert.equal(sEmptyOnline.prunedVanished, 0);
      assert.equal(sEmptyOnline.artifacts, 14);
      assert.ok(sEmptyOnline.pruneCircuitBreakers.some((b) => b.scope === "online:flaky" && b.vanishedCount === 4));

      // Restore online OK; delete 2 of 10 local docs (20% <= 30%) -> cleanly pruned!
      writeFileSync(onlineFlag, "ok", "utf8");
      unlinkSync(join(docsDir, "doc-09.md"));
      unlinkSync(join(docsDir, "doc-10.md"));
      const s3 = await runIngest(opened.db, opened.cfg, opened.kbRoot);
      assert.equal(s3.prunedVanished, 2);
      assert.equal(s3.artifacts, 12);
      assert.deepEqual(s3.pruneCircuitBreakers, []);

      // Delete 4 of remaining 8 local docs (50% > 30%) -> trips circuit breaker & preserves all 8 local rows!
      for (const n of ["05", "06", "07", "08"]) unlinkSync(join(docsDir, `doc-${n}.md`));
      const s4 = await runIngest(opened.db, opened.cfg, opened.kbRoot);
      assert.equal(s4.prunedVanished, 0, ">30% vanished must trip circuit breaker");
      assert.equal(s4.artifacts, 12, "all 8 local + 4 online artifacts must be preserved");
      assert.equal(s4.pruneCircuitBreakers.length, 1);
      assert.equal(s4.pruneCircuitBreakers[0]?.scope, "docs");
      assert.equal(s4.pruneCircuitBreakers[0]?.priorCount, 8);
      assert.equal(s4.pruneCircuitBreakers[0]?.vanishedCount, 4);
      assert.equal(searchKb(opened.db, "PRUNE_GUARD_DOC_5", { scope: "work_only" }).hits.length, 1);

      // Explicit allowMassPrune escape hatch allows intentional bulk deletion
      const s5 = await runIngest(opened.db, opened.cfg, opened.kbRoot, { allowMassPrune: true });
      assert.equal(s5.prunedVanished, 4);
      assert.equal(s5.artifacts, 8);
    } finally {
      opened.close();
    }
  });

  it("runs binary extraction asynchronously in Phase 1 with db.isTransaction === false (zero split transaction)", async () => {
    const root = makeTempDir("kb-phase1-bin-");
    const fakeKbRoot = join(root, "kb-root");
    mkdirSync(join(fakeKbRoot, "scripts"), { recursive: true });
    writeFileSync(
      join(fakeKbRoot, "scripts", "extract_doc.py"),
      [
        `import sys, json, time`,
        `paths = json.loads(sys.stdin.read())`,
        `time.sleep(0.18)`,
        `out = [{"path": p, "ok": True, "text": "# Extracted HTML\\nASYNC_BIN_BODY_991", "headings": ["Extracted HTML"], "meta": {"title": "Extracted"}} for p in paths]`,
        `sys.stdout.write(json.dumps(out))`,
      ].join("\n"),
      "utf8",
    );
    const { cfgPath, docsDir } = makeConfig(root);
    writeFileSync(join(docsDir, "report.html"), "<html><body><h1>Report</h1><p>hi</p></body></html>", "utf8");

    const opened = openKb(cfgPath);
    try {
      const p = runIngest(opened.db, opened.cfg, fakeKbRoot, { skipOnline: true });
      await new Promise((r) => setTimeout(r, 40));
      assert.equal(opened.db.isTransaction, false, "SQLite tx must NOT be open while Python extractor runs in Phase 1");
      const st = await p;
      assert.equal(opened.db.isTransaction, false);
      assert.equal(st.officeParsed, 1);
      assert.equal(searchKb(opened.db, "ASYNC_BIN_BODY_991", { scope: "work_only" }).hits.length, 1);
    } finally {
      opened.close();
    }
  });

  it("preserves is_view: true online plugin views across normal and --skip-online ingests while cleaning non-online orphan views", async () => {
    const root = makeTempDir("kb-online-views-");
    const viewPlugin = join(root, "view-plugin.mjs");
    writeFileSync(
      viewPlugin,
      `process.stdout.write(JSON.stringify({ id: "pulse-weekly-1", title: "Weekly Pulse View", domain: "work:main", sensitivity: "public_work", observer: "pulse-bot", summary: "ONLINE_IS_VIEW_PERSIST_881", is_view: true, ts: Date.now() }) + "\\n");\n`,
      "utf8",
    );
    const { cfgPath, docsDir } = makeConfig(root, {
      onlineSources: [{ id: "pulse", name: "Pulse", script: viewPlugin, enabled: true, timeoutMs: 5000 }],
    });
    writeFileSync(join(docsDir, "local.md"), "# Local\nLOCAL_DOC_WITH_ONLINE_VIEW\n", "utf8");

    const opened = openKb(cfgPath);
    try {
      // Run 1: normal ingest writes the is_view: true online view (with source_artifact = art:online:pulse-weekly-1, no artifacts row)
      const s1 = await runIngest(opened.db, opened.cfg, opened.kbRoot);
      assert.equal(s1.artifacts, 1);
      const artRow = opened.db
        .prepare("SELECT id FROM artifacts WHERE id = 'art:online:pulse-weekly-1'")
        .get() as { id: string } | undefined;
      assert.equal(artRow, undefined, "is_view online items do not create artifacts rows");

      const getOnlineView = () =>
        opened.db
          .prepare("SELECT view_key, topic, text, source_artifact FROM views WHERE view_key = 'online:pulse-weekly-1'")
          .get() as { view_key: string; topic: string; text: string; source_artifact: string } | undefined;

      const v1 = getOnlineView();
      assert.ok(v1, "is_view online view must survive normal ingest finalize orphan cleanup");
      assert.equal(v1.source_artifact, "art:online:pulse-weekly-1");
      assert.equal(v1.topic, "Weekly Pulse View");
      assert.equal(v1.text, "ONLINE_IS_VIEW_PERSIST_881");

      // Seed a non-online orphan view whose source_artifact does not exist -> must still be pruned
      opened.db
        .prepare(
          "INSERT INTO views(view_key, domain, entity_id, observer, topic, text, source_artifact, sensitivity) VALUES ('orphan:gone', 'work:main', NULL, 'test', 'Orphan', 'stale', 'art:doc:vanished', 'public_work')",
        )
        .run();

      // Run 2: second normal ingest keeps the is_view online view and cleans the non-online orphan view
      await runIngest(opened.db, opened.cfg, opened.kbRoot);
      assert.ok(getOnlineView(), "is_view online view must persist across repeated normal ingests");
      const orphanRow = opened.db.prepare("SELECT view_key FROM views WHERE view_key = 'orphan:gone'").get();
      assert.equal(orphanRow, undefined, "non-online orphan view must still be cleaned up");

      // Run 3: --skip-online ingest MUST also keep the is_view online view intact
      await runIngest(opened.db, opened.cfg, opened.kbRoot, { skipOnline: true });
      const v3 = getOnlineView();
      assert.ok(v3, "is_view online view must persist across --skip-online ingests");
      assert.equal(v3.text, "ONLINE_IS_VIEW_PERSIST_881");
    } finally {
      opened.close();
    }
  });
});

describe("W0-C.3: Short-lived RO readers, WAL 64 MiB limit, compact/recover CLI & SQLITE_READONLY_RECOVERY (264)", () => {
  it("sets 64 MiB journal_size_limit, runs Phase 3 7d parse_cache GC, truncates WAL to 0B via compact CLI, and live idle MCP never pins WAL", async () => {
    const root = makeTempDir("kb-wal-compact-");
    const { cfgPath, cfg, docsDir } = makeConfig(root);
    writeFileSync(join(docsDir, "alpha.md"), "# Alpha\nWAL_COMPACT_TOKEN_301\n", "utf8");

    const opened = openKb(cfgPath);
    try {
      const limRow = opened.db.prepare("PRAGMA journal_size_limit").get() as { journal_size_limit?: number };
      assert.equal(Number(limRow.journal_size_limit), WAL_JOURNAL_SIZE_LIMIT_BYTES);

      await runIngest(opened.db, opened.cfg, opened.kbRoot, { skipOnline: true });

      // Test Phase 3 7-day orphan parse_cache GC
      const now = Date.now();
      const put = opened.db.prepare(
        "INSERT OR REPLACE INTO parse_cache(uri, mtime, bytes, text, text_gz, headings_json, parse_status, parse_note, cached_at) VALUES (?, 1, 10, '', NULL, '[]', 'ok', '', ?)",
      );
      put.run(join(docsDir, "alpha.md"), now - 20 * 86_400_000); // active artifact -> MUST survive
      put.run("/tmp/fictional/recent-orphan.pdf", now - 2 * 86_400_000); // <7d orphan -> MUST survive
      put.run("/tmp/fictional/old-orphan.pdf", now - 10 * 86_400_000); // >7d orphan -> MUST be pruned
      const maint = runPostIngestMaintenance(opened.db, { nowMs: now });
      assert.equal(maint.parseCachePruned, 1);
      const remainingUris = (opened.db.prepare("SELECT uri FROM parse_cache ORDER BY uri").all() as { uri: string }[]).map((r) => r.uri);
      assert.ok(remainingUris.includes(join(docsDir, "alpha.md")));
      assert.ok(remainingUris.includes("/tmp/fictional/recent-orphan.pdf"));
      assert.ok(!remainingUris.includes("/tmp/fictional/old-orphan.pdf"));
    } finally {
      opened.close();
    }

    // Start a live MCP stdio child process, run a tools/call query, and keep the MCP process ALIVE & IDLE
    const mcp = spawn(process.execPath, [KB_CLI_PATH, "--config", cfgPath, "mcp"], {
      stdio: ["pipe", "pipe", "pipe"],
    });
    let mcpOut = "";
    mcp.stdout?.on("data", (c: Buffer) => { mcpOut += c.toString("utf8"); });
    try {
      mcp.stdin?.write(JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: {} }) + "\n");
      mcp.stdin?.write(
        JSON.stringify({
          jsonrpc: "2.0",
          id: 2,
          method: "tools/call",
          params: { name: "kb_search", arguments: { query: "WAL_COMPACT_TOKEN_301" } },
        }) + "\n",
      );
      const deadline = Date.now() + 4000;
      while (!mcpOut.includes('"id":2') && Date.now() < deadline) {
        await new Promise((r) => setTimeout(r, 20));
      }
      assert.ok(mcpOut.includes("WAL_COMPACT_TOKEN_301"), `MCP query failed: ${mcpOut}`);

      // Generate uncheckpointed WAL frames while MCP child remains ALIVE & IDLE
      const writer = new DatabaseSync(cfg.dbPath);
      writer.exec("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;");
      for (let i = 0; i < 40; i++) {
        writer.prepare("INSERT OR REPLACE INTO meta(key, val) VALUES (?, ?)").run(`wal_pad_${i}`, "x".repeat(4000));
      }
      assert.ok(existsSync(`${cfg.dbPath}-wal`) && statSync(`${cfg.dbPath}-wal`).size > 0, "expected non-empty WAL before compact");
      // Compact directly while MCP child is alive & idle -> walBusy MUST be 0 and walBytesAfter === 0!
      const res = compactDb(writer);
      assert.equal(res.walBusy, 0, "idle short-lived MCP reader must NOT pin WAL frames");
      assert.equal(res.walBytesAfter, 0, "compactDb must truncate WAL to 0 bytes");
      writer.close();

      // Run CLI `kb compact` end-to-end after generating fresh WAL frames
      const writer2 = new DatabaseSync(cfg.dbPath);
      writer2.exec("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;");
      writer2.prepare("INSERT OR REPLACE INTO meta(key, val) VALUES ('wal_pad_cli', ?)").run("y".repeat(8000));
      writer2.close();
      const { stdout: compactOut } = await execFileAsync(process.execPath, [KB_CLI_PATH, "--config", cfgPath, "compact"]);
      assert.match(compactOut, /wal=0 B/);
      const walPath = `${cfg.dbPath}-wal`;
      assert.equal(existsSync(walPath) ? statSync(walPath).size : 0, 0);
    } finally {
      mcp.stdin?.end();
      try { mcp.kill("SIGTERM"); } catch { /* ignore */ }
      await Promise.race([
        new Promise<void>((resolve) => mcp.once("close", () => resolve())),
        new Promise<void>((resolve) => setTimeout(() => { try { mcp.kill("SIGKILL"); } catch { /* ignore */ } resolve(); }, 1000)),
      ]);
    }
  });

  it("refuses RW fallback on unrecovered WAL without -shm (SQLITE_READONLY_RECOVERY / 264) and recovers immediately via recover CLI", async () => {
    const root = makeTempDir("kb-crash-recover-");
    const { cfgPath, cfg, docsDir, dataDir } = makeConfig(root);
    writeFileSync(join(docsDir, "base.md"), "# Base\nBASE_DOC_TOKEN\n", "utf8");

    const opened = openKb(cfgPath);
    await runIngest(opened.db, opened.cfg, opened.kbRoot, { skipOnline: true });
    opened.close();

    // Create a WAL-only committed row with wal_autocheckpoint=0, then copy db + -wal WITHOUT -shm to simulate crash
    const srcWriter = new DatabaseSync(cfg.dbPath);
    srcWriter.exec("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;");
    srcWriter.prepare("INSERT OR REPLACE INTO meta(key, val) VALUES ('wal_only_marker', 'SURVIVED_CRASH_777')").run();
    const crashedPath = join(dataDir, "crashed.sqlite");
    copyFileSync(cfg.dbPath, crashedPath);
    copyFileSync(`${cfg.dbPath}-wal`, `${crashedPath}-wal`);
    srcWriter.close();

    // Replace cfg.dbPath with crashed state (non-empty -wal, NO -shm)
    rmSync(cfg.dbPath, { force: true });
    rmSync(`${cfg.dbPath}-wal`, { force: true });
    rmSync(`${cfg.dbPath}-shm`, { force: true });
    renameSync(crashedPath, cfg.dbPath);
    renameSync(`${crashedPath}-wal`, `${cfg.dbPath}-wal`);
    assert.equal(existsSync(`${cfg.dbPath}-wal`), true);
    assert.ok(statSync(`${cfg.dbPath}-wal`).size > 0);
    assert.equal(existsSync(`${cfg.dbPath}-shm`), false);

    // 1. withReadOnlyDb throws KbReadOnlyRecoveryError (264) and NEVER creates -shm or switches RW
    assert.throws(
      () => withReadOnlyDb(cfg.dbPath, (db) => db.prepare("SELECT val FROM meta WHERE key = 'wal_only_marker'").get()),
      (err: unknown) => err instanceof KbReadOnlyRecoveryError && err.errcode === SQLITE_READONLY_RECOVERY,
    );
    assert.equal(existsSync(`${cfg.dbPath}-shm`), false, "RO guard must not create -shm in crash state");

    // 2. Read-only CLI `search` fails cleanly with ut kb recover guidance and NEVER creates -shm
    await assert.rejects(
      () => execFileAsync(process.execPath, [KB_CLI_PATH, "--config", cfgPath, "search", "BASE_DOC_TOKEN"]),
      (err: { stderr?: string }) => /SQLITE_READONLY_RECOVERY|ut kb recover/.test(String(err.stderr ?? "")),
    );
    assert.equal(existsSync(`${cfg.dbPath}-shm`), false, "read-only CLI must not create -shm in crash state");

    // 3. Run `cli.ts recover` (single-writer WAL recovery) -> recovers immediately and preserves WAL-only row!
    const { stdout } = await execFileAsync(process.execPath, [KB_CLI_PATH, "--config", cfgPath, "recover"]);
    assert.match(stdout, /quick_check=ok/);
    assert.match(stdout, /wal=0 B/);

    // Subsequent RO read succeeds immediately and sees the WAL-committed marker!
    const marker = withReadOnlyDb(
      cfg.dbPath,
      (db) => (db.prepare("SELECT val FROM meta WHERE key = 'wal_only_marker'").get() as { val: string } | undefined)?.val,
    );
    assert.equal(marker, "SURVIVED_CRASH_777");

    // Direct recoverDb() call is also idempotent on clean DB
    const rec2 = recoverDb(cfg.dbPath);
    assert.equal(rec2.quickCheck, "ok");
    assert.equal(rec2.walBytesAfter, 0);
  });

  it("watcher catches openDb failures without unhandled rejection, resets running state, and recovers on subsequent change", async () => {
    const root = makeTempDir("kb-watch-opendb-err-");
    const { cfg, docsDir } = makeConfig(root, { watchDirs: [join(root, "docs")] });

    // Place a directory at cfg.dbPath so real openDb(cfg.dbPath) throws immediately (SQLITE_CANTOPEN)
    mkdirSync(cfg.dbPath, { recursive: true });

    const unhandled: unknown[] = [];
    const onUnhandled = (reason: unknown) => {
      unhandled.push(reason);
    };
    process.on("unhandledRejection", onUnhandled);

    let firstErrorSeen!: () => void;
    const firstErrorP = new Promise<void>((r) => {
      firstErrorSeen = r;
    });
    const origConsoleError = console.error;
    console.error = (...args: unknown[]) => {
      if (String(args[0] ?? "").includes("[watch] sync error:")) {
        firstErrorSeen();
      }
      origConsoleError(...args);
    };

    let recoveredSync!: (summary: string) => void;
    const recoveredSyncP = new Promise<string>((r) => {
      recoveredSync = r;
    });

    const watcher = startLocalWatchers(
      cfg.dbPath,
      cfg,
      root,
      undefined,
      undefined,
      (summary) => recoveredSync(summary),
      { debounceMs: 25 },
    );

    try {
      assert.equal(watcher.watchedCount, 1);

      // Trigger #1: openDb throws -> must be caught inside try/catch, zero unhandledRejection, running resets to false
      writeFileSync(join(docsDir, "first.md"), "# First\nWATCH_OPENDB_FIRST_1\n", "utf8");
      await Promise.race([
        firstErrorP,
        new Promise<never>((_, rej) => setTimeout(() => rej(new Error("watcher did not catch openDb error")), 4000)),
      ]);
      // Allow any microtasks to settle so an unhandledRejection would surface immediately
      await new Promise((r) => setTimeout(r, 30));
      assert.equal(unhandled.length, 0, `unexpected unhandledRejection: ${String(unhandled[0])}`);

      // Unblock cfg.dbPath so openDb succeeds on next file event
      rmSync(cfg.dbPath, { recursive: true, force: true });

      // Trigger #2: must NOT be deadlocked with running=true; opens DB cleanly and indexes both files
      writeFileSync(join(docsDir, "second.md"), "# Second\nWATCH_OPENDB_SECOND_2\n", "utf8");
      const summary = await Promise.race([
        recoveredSyncP,
        new Promise<never>((_, rej) => setTimeout(() => rej(new Error("watcher stayed deadlocked after openDb error")), 4000)),
      ]);
      assert.match(summary, /2 arts/);
      assert.equal(unhandled.length, 0);

      const hits = withReadOnlyDb(cfg.dbPath, (db) => ({
        first: searchKb(db, "WATCH_OPENDB_FIRST_1", { scope: "work_only" }).hits.length,
        second: searchKb(db, "WATCH_OPENDB_SECOND_2", { scope: "work_only" }).hits.length,
      }));
      assert.equal(hits.first, 1);
      assert.equal(hits.second, 1);
    } finally {
      watcher.close();
      console.error = origConsoleError;
      process.off("unhandledRejection", onUnhandled);
    }
  });
});

describe("W0-C.4: Legacy wiki-view/ disabled by default with explicit opt-in", () => {
  it("skips wiki-view/ generation by default and generates it only when enableLegacyWikiView: true", async () => {
    const root = makeTempDir("kb-wikiview-off-");
    const { cfgPath, cfg, docsDir } = makeConfig(root);
    writeFileSync(join(docsDir, "note.md"), "# Note\nWIKIVIEW_OPTIN_TEST\n", "utf8");

    const opened = openKb(cfgPath);
    try {
      const sDefault = await runIngest(opened.db, opened.cfg, opened.kbRoot, { skipOnline: true });
      assert.equal(sDefault.wikiViewPages, 0);
      assert.equal(sDefault.wikiViewCommit, "disabled");
      assert.equal(existsSync(cfg.wikiViewDir!), false, "wiki-view/ must NOT be generated by default");

      const sOptIn = await runIngest(opened.db, opened.cfg, opened.kbRoot, {
        skipOnline: true,
        enableLegacyWikiView: true,
      });
      assert.ok(sOptIn.wikiViewPages >= 4);
      assert.notEqual(sOptIn.wikiViewCommit, "disabled");
      assert.equal(existsSync(join(cfg.wikiViewDir!, "index.md")), true);
    } finally {
      opened.close();
    }
  });
});

describe("W0-C.5: Capped retryOcr backoff & collision-free Codex session IDs", () => {
  it("stops retrying low-text PDF OCR after max attempts, respects backoff, and resets when file mtime changes", async () => {
    // Unit-level helper verification
    const now = 1_700_000_000_000;
    const note1 = formatOcrRetryNote("pages=2, ocr=false", 0, now, { maxAttempts: 3, backoffMs: [60_000, 300_000] });
    assert.match(note1, /ocr_attempts=1/);
    assert.equal(
      shouldRetryOcr({ ext: ".pdf", category: "office_doc", parseStatus: "partial", parsedChars: 0, parseNote: note1 }, now + 10_000, 3),
      false,
      "must not retry before backoff expires",
    );
    assert.equal(
      shouldRetryOcr({ ext: ".pdf", category: "office_doc", parseStatus: "partial", parsedChars: 0, parseNote: note1 }, now + 61_000, 3),
      true,
      "may retry after backoff expires",
    );
    const note3 = formatOcrRetryNote(note1, 2, now, { maxAttempts: 3, backoffMs: [60_000] });
    assert.match(note3, /ocr_attempts=3/);
    assert.match(note3, /ocr_exhausted=true/);
    assert.equal(
      shouldRetryOcr({ ext: ".pdf", category: "office_doc", parseStatus: "partial", parsedChars: 0, parseNote: note3 }, now + 999_999_999, 3),
      false,
      "must stop permanently once max attempts reached",
    );

    // End-to-end verification with mock Python extractor counting exact invocations across 6 runs
    const root = makeTempDir("kb-ocr-cap-");
    const fakeKbRoot = join(root, "kb-root");
    const callsLog = join(root, "py-calls.log");
    mkdirSync(join(fakeKbRoot, "scripts"), { recursive: true });
    writeFileSync(
      join(fakeKbRoot, "scripts", "extract_doc.py"),
      [
        `import sys, json`,
        `paths = json.loads(sys.stdin.read())`,
        `with open(${JSON.stringify(callsLog)}, "a") as f:`,
        `  for p in paths: f.write(p + "\\n")`,
        `out = [{"path": p, "ok": True, "text": "", "headings": [], "meta": {"pages": 3, "low_text_pages": 3, "toc": 0, "ocr": False}} for p in paths]`,
        `sys.stdout.write(json.dumps(out))`,
      ].join("\n"),
      "utf8",
    );

    const folderDir = join(root, "pdfs");
    mkdirSync(folderDir, { recursive: true });
    const pdfPath = join(folderDir, "scanned-diagram.pdf");
    writeFileSync(pdfPath, "%PDF-1.4\n% synthetic empty scan\n", "utf8");

    const { cfgPath } = makeConfig(root, {
      wikiMounts: [],
      folderMounts: [
        {
          id: "pdfs",
          path: folderDir,
          domain: "work:main",
          category: "office_doc",
          maxDepth: 2,
          extensions: [".pdf"],
        },
      ],
    });

    const callCount = () => (existsSync(callsLog) ? readFileSync(callsLog, "utf8").trim().split("\n").filter(Boolean).length : 0);

    const opened = openKb(cfgPath);
    try {
      // Run 1: initial extraction -> attempt 1
      await runIngest(opened.db, opened.cfg, fakeKbRoot, { skipOnline: true, ocrMaxAttempts: 3, ocrRetryBackoffMs: [60_000, 60_000] });
      assert.equal(callCount(), 1);

      // Run 2 immediately (within 60s backoff) -> 0 new Python calls!
      await runIngest(opened.db, opened.cfg, fakeKbRoot, { skipOnline: true, ocrMaxAttempts: 3, ocrRetryBackoffMs: [60_000, 60_000] });
      assert.equal(callCount(), 1, "backoff must suppress immediate OCR retry");

      // Runs 3..6 with 0ms backoff -> attempt 2, attempt 3 (exhausted), then 0 calls on runs 5 and 6!
      // Expire the backoff window in DB so we don't sleep 60s in unit tests
      const pastTs = Date.now() - 10_000;
      const artRow = opened.db
        .prepare("SELECT id, parse_note FROM artifacts WHERE id LIKE '%scanned-diagram.pdf'")
        .get() as { id: string; parse_note: string };
      opened.db
        .prepare("UPDATE artifacts SET parse_note = ? WHERE id = ?")
        .run(artRow.parse_note.replace(/ocr_retry_after=\d+/, `ocr_retry_after=${pastTs}`), artRow.id);
      const cacheRow = opened.db
        .prepare("SELECT uri, parse_note FROM parse_cache WHERE uri = ?")
        .get(pdfPath) as { uri: string; parse_note: string };
      opened.db
        .prepare("UPDATE parse_cache SET parse_note = ? WHERE uri = ?")
        .run(cacheRow.parse_note.replace(/ocr_retry_after=\d+/, `ocr_retry_after=${pastTs}`), cacheRow.uri);

      await runIngest(opened.db, opened.cfg, fakeKbRoot, { skipOnline: true, ocrMaxAttempts: 3, ocrRetryBackoffMs: [0, 0, 0] });
      assert.equal(callCount(), 2);
      await runIngest(opened.db, opened.cfg, fakeKbRoot, { skipOnline: true, ocrMaxAttempts: 3, ocrRetryBackoffMs: [0, 0, 0] });
      assert.equal(callCount(), 3);
      await runIngest(opened.db, opened.cfg, fakeKbRoot, { skipOnline: true, ocrMaxAttempts: 3, ocrRetryBackoffMs: [0, 0, 0] });
      await runIngest(opened.db, opened.cfg, fakeKbRoot, { skipOnline: true, ocrMaxAttempts: 3, ocrRetryBackoffMs: [0, 0, 0] });
      assert.equal(callCount(), 3, "retryOcr must stop permanently after ocrMaxAttempts (no infinite loop)");

      // Modifying the PDF resets retry state and triggers a fresh extraction
      writeFileSync(pdfPath, "%PDF-1.4\n% updated scan content\n", "utf8");
      const future = new Date(Date.now() + 5000);
      utimesSync(pdfPath, future, future);
      await runIngest(opened.db, opened.cfg, fakeKbRoot, { skipOnline: true, ocrMaxAttempts: 3, ocrRetryBackoffMs: [0, 0, 0] });
      assert.equal(callCount(), 4, "modified PDF must reset OCR retry cap");
    } finally {
      opened.close();
    }
  });

  it("assigns collision-free IDs to same-day Codex sessions sharing identical date prefixes and stream-parses JSONL", async () => {
    const root = makeTempDir("kb-codex-ids-");
    const codexDir = join(root, "codex-sessions", "2026", "12", "07");
    mkdirSync(codexDir, { recursive: true });

    const files = [
      join(codexDir, "rollout-2026-12-07T08-12-34-aaaa1111-1111-1111-1111-111111111111.jsonl"),
      join(codexDir, "rollout-2026-12-07T08-12-34-aaaa1111-2222-2222-2222-222222222222.jsonl"),
      join(codexDir, "rollout-2026-12-07T08-12-34-aaaa1111-3333-3333-3333-333333333333.jsonl"),
    ];

    // Pure helper produces 3 distinct IDs despite sharing the first 36 chars
    const ids = files.map((f) => sessionArtifactId("codex", f, join(root, "codex-sessions")));
    assert.equal(new Set(ids).size, 3);

    const makeCodexJsonl = (n: number) =>
      [
        JSON.stringify({ type: "session_meta", payload: { cwd: "/tmp/fictional/work/project-alpha" } }),
        JSON.stringify({
          type: "response_item",
          payload: { role: "user", content: [{ type: "input_text", text: `决定采用方案 ${n} 来消除 Codex 会话碰撞问题 CODEX_SESSION_TOKEN_${n}` }] },
        }),
        JSON.stringify({
          type: "response_item",
          payload: { role: "assistant", content: [{ type: "output_text", text: `架构结论 ${n}：` + "详细分析与实现验证说明。".repeat(45) }] },
        }),
        JSON.stringify({
          type: "response_item",
          payload: { role: "user", content: [{ type: "input_text", text: `确认落地检查清单 ${n}` }] },
        }),
      ].join("\n") + "\n";

    files.forEach((f, idx) => writeFileSync(f, makeCodexJsonl(idx + 1), "utf8"));

    const { cfgPath } = makeConfig(root, {
      wikiMounts: [],
      agentLogSources: [{ kind: "codex", path: join(root, "codex-sessions") }],
    });

    const opened = openKb(cfgPath);
    try {
      const st = await runIngest(opened.db, opened.cfg, opened.kbRoot, { skipOnline: true });
      const arts = opened.db
        .prepare("SELECT id, title FROM artifacts WHERE kind = 'session_digest' ORDER BY id")
        .all() as { id: string; title: string }[];
      const evs = opened.db
        .prepare("SELECT event_key, artifact_id FROM events WHERE kind = 'agent_session' ORDER BY event_key")
        .all() as { event_key: string; artifact_id: string }[];

      assert.equal(arts.length, 3, `expected 3 distinct Codex session artifacts, got ${JSON.stringify(arts)}`);
      assert.equal(new Set(arts.map((a) => a.id)).size, 3);
      assert.equal(evs.length, 3, `expected 3 distinct Codex session events, got ${JSON.stringify(evs)}`);
      assert.equal(new Set(evs.map((e) => e.event_key)).size, 3);
      assert.equal(st.artifacts, 3);

      // Mark one Codex session private_self, then run incremental Run 2 -> skips all 3 AND preserves private_self!
      const privateSessionId = arts[0]!.id;
      opened.db.prepare("UPDATE artifacts SET sensitivity = 'private_self' WHERE id = ?").run(privateSessionId);

      const st2 = await runIngest(opened.db, opened.cfg, opened.kbRoot, { skipOnline: true });
      assert.equal(st2.incrementalSkipped, 3);
      assert.equal(st2.prunedVanished, 0);
      assert.equal(st2.artifacts, 3);

      const sensAfter = (
        opened.db.prepare("SELECT sensitivity FROM artifacts WHERE id = ?").get(privateSessionId) as { sensitivity: string }
      ).sensitivity;
      assert.equal(sensAfter, "private_self", "incremental session touchSeen must preserve private_self sensitivity");
    } finally {
      opened.close();
    }
  });

  it("preserves private_self sensitivity on incremental repo-card touchSeen", async () => {
    const root = makeTempDir("kb-repo-sens-");
    const repoRoot = join(root, "repos");
    const sampleRepo = join(repoRoot, "alpha-repo");
    mkdirSync(sampleRepo, { recursive: true });
    writeFileSync(join(sampleRepo, "README.md"), "# Alpha Repo\nREPO_SENS_PRESERVE_TEST\n", "utf8");

    const { cfgPath } = makeConfig(root, {
      wikiMounts: [],
      repoRoots: [{ path: repoRoot, domain: "work:main", org: "TestOrg" }],
    });

    const opened = openKb(cfgPath);
    try {
      const s1 = await runIngest(opened.db, opened.cfg, opened.kbRoot, { skipOnline: true });
      assert.ok(s1.reposDiscovered >= 1);

      const cardRow = opened.db
        .prepare("SELECT id, sensitivity FROM artifacts WHERE kind = 'repo_card' LIMIT 1")
        .get() as { id: string; sensitivity: string } | undefined;
      assert.ok(cardRow, "expected repo_card artifact");
      assert.equal(cardRow.sensitivity, "public_work");

      // Elevate repo card to private_self and confirm incremental touchSeen preserves it
      opened.db.prepare("UPDATE artifacts SET sensitivity = 'private_self' WHERE id = ?").run(cardRow.id);
      const s2 = await runIngest(opened.db, opened.cfg, opened.kbRoot, { skipOnline: true });
      assert.ok(s2.incrementalSkipped >= 1);

      const cardAfter = opened.db
        .prepare("SELECT sensitivity FROM artifacts WHERE id = ?")
        .get(cardRow.id) as { sensitivity: string };
      assert.equal(cardAfter.sensitivity, "private_self", "incremental repo_card touchSeen must preserve private_self");
    } finally {
      opened.close();
    }
  });
});
