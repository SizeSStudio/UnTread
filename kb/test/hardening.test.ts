// Regression tests for Issue #245:
// 1. Fail-closed KB scope isolation (query.ts, dispatch.ts, mcp.ts)
// 2. Hygiene Gate H5 genuine invariants & honest skipped reporting (bench.ts)
// 3. Resilient JSON parsing on corrupted meta_json / aliases_json / headings_json (query.ts, server.ts)
// 4. Watcher dirty rerun when changes arrive mid-ingest (watch.ts)
// 5. SQLite tx boundaries, atomic finishRun(), shared-connection mutex, snapshot read tx, & conditional syncSensitivityByDomain
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import http from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { after, describe, it } from "node:test";
import { fileURLToPath } from "node:url";
import {
  addEntityAlias,
  browseTarget,
  buildSnapshotPayload,
  dispatchKbTool,
  entityScopeClause,
  exportStandaloneHtml,
  getDocumentOutline,
  getFullDocument,
  getOverview,
  getPeople,
  getRecentDocs,
  getTimeline,
  initSchema,
  listEntities,
  mergeEntities,
  needsSensitivitySync,
  openDb,
  openKb,
  queryClaims,
  queryViews,
  readChunk,
  resolveEffectiveScope,
  resolveMcpEnvScope,
  runHygieneGate,
  runIngest,
  saveHumanOverride,
  scopeClause,
  searchKb,
  startInspectorServer,
  startLocalWatchers,
  syncSensitivityByDomain,
  withDbWriteLock,
} from "../src/index.ts";
import { cjkTokenize } from "../src/tokenize.ts";
import type { AccessScope, KbConfig } from "../src/types.ts";
import { parseMcpCliOptions, resolveMcpServerScope } from "../src/mcp.ts";

const KB_CLI_PATH = fileURLToPath(new URL("../src/cli.ts", import.meta.url));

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

function seedScopedFixture(db: DatabaseSync): void {
  const now = Date.now();
  const insEnt = db.prepare(
    "INSERT INTO entities(id, kind, domain, name, summary, aliases_json, meta_json, source, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, 'seed', '2026-06-01T00:00:00Z')",
  );
  insEnt.run("ent:repo:beacon", "repo", "work:main", "Beacon Engine", "Work repo", JSON.stringify(["Beacon"]), "{}");
  insEnt.run("ent:person:casey", "person", "work:main", "Casey Work", "Work peer", "[]", JSON.stringify({ role: "eng" }));
  insEnt.run("ent:topic:papers", "topic", "study:ai", "Paper Vault", "Study notes", JSON.stringify(["Vault"]), "{}");
  insEnt.run("ent:proj:diary", "project", "study:personal", "Private Vault", "Personal diary", JSON.stringify(["Diary"]), "{}");
  insEnt.run("ent:person:riley", "person", "study:personal", "Riley Private", "Personal contact", "[]", "{}");

  const insArt = db.prepare(`
    INSERT INTO artifacts(id, kind, category, domain, entity_id, mount_id, uri, title, summary, mtime, bytes, parsed_chars, headings_json, sensitivity)
    VALUES (?, ?, ?, ?, ?, 'test', ?, ?, ?, ?, 200, 200, ?, ?)
  `);
  insArt.run(
    "art:work:beacon",
    "markdown",
    "repo_doc",
    "work:main",
    "ent:repo:beacon",
    "/tmp/fictional/beacon.md",
    "Beacon Design FAILCLOSED_SHARED",
    "Work summary",
    now - 1000,
    JSON.stringify(["Overview"]),
    "public_work",
  );
  insArt.run(
    "art:study:paper",
    "markdown",
    "wiki_note",
    "study:ai",
    "ent:topic:papers",
    "/tmp/fictional/paper.md",
    "Paper Notes FAILCLOSED_SHARED",
    "Study summary",
    now - 2000,
    JSON.stringify(["Notes"]),
    "standard",
  );
  insArt.run(
    "art:priv:diary",
    "markdown",
    "wiki_note",
    "study:personal",
    "ent:proj:diary",
    "/tmp/fictional/diary.md",
    "Private Diary FAILCLOSED_SHARED",
    "Private summary",
    now - 3000,
    JSON.stringify(["Secret"]),
    "private_self",
  );
  insArt.run(
    "art:online:feishu:dm:dm42",
    "feishu_dm",
    "online_source",
    "work:main",
    "ent:repo:beacon",
    "feishu://dm/dm42",
    "Private DM FAILCLOSED_SHARED",
    "DM summary",
    now - 4000,
    JSON.stringify(["DM"]),
    "private_self",
  );

  const insChunk = db.prepare(
    "INSERT INTO chunks(artifact_id, domain, entity_id, ord, heading, raw_text, est_tokens) VALUES (?, ?, ?, 0, ?, ?, 40)",
  );
  const insFts = db.prepare("INSERT INTO chunks_fts(rowid, heading_tok, body_tok) VALUES (?, ?, ?)");
  const addChunk = (aid: string, domain: string, entId: string, heading: string, body: string) => {
    const r = insChunk.run(aid, domain, entId, heading, body);
    insFts.run(Number(r.lastInsertRowid), cjkTokenize(heading), cjkTokenize(body));
  };
  addChunk("art:work:beacon", "work:main", "ent:repo:beacon", "Overview", "FAILCLOSED_SHARED WORK_TOKEN_901");
  addChunk("art:study:paper", "study:ai", "ent:topic:papers", "Notes", "FAILCLOSED_SHARED STUDY_TOKEN_902");
  addChunk("art:priv:diary", "study:personal", "ent:proj:diary", "Secret", "FAILCLOSED_SHARED PRIVATE_TOKEN_903");
  addChunk("art:online:feishu:dm:dm42", "work:main", "ent:repo:beacon", "DM", "FAILCLOSED_SHARED DM_TOKEN_904");

  const insClaim = db.prepare(
    "INSERT INTO claims(claim_key, domain, entity_id, topic, text, status, source_artifact, doc_date, sensitivity) VALUES (?, ?, ?, ?, ?, 'active', ?, '2026-06-01', ?)",
  );
  insClaim.run("c:w", "work:main", "ent:repo:beacon", "SharedTopic", "WORK_CLAIM_901", "art:work:beacon", "public_work");
  insClaim.run("c:s", "study:ai", "ent:topic:papers", "SharedTopic", "STUDY_CLAIM_902", "art:study:paper", "standard");
  insClaim.run("c:p", "study:personal", "ent:proj:diary", "SharedTopic", "PRIVATE_CLAIM_903", "art:priv:diary", "private_self");

  const insEv = db.prepare(
    "INSERT INTO events(event_key, kind, domain, entity_id, ts, agent, summary, artifact_id, decision_cues, sensitivity) VALUES (?, 'decision', ?, ?, '2026-06-01 10:00', 'human', ?, ?, 1, ?)",
  );
  insEv.run("e:w", "work:main", "ent:repo:beacon", "WORK_EVENT_901", "art:work:beacon", "public_work");
  insEv.run("e:s", "study:ai", "ent:topic:papers", "STUDY_EVENT_902", "art:study:paper", "standard");
  insEv.run("e:p", "study:personal", "ent:proj:diary", "PRIVATE_EVENT_903", "art:priv:diary", "private_self");

  const insView = db.prepare(
    "INSERT INTO views(view_key, domain, entity_id, observer, topic, text, source_artifact, sensitivity) VALUES (?, ?, ?, 'obs', 'SharedView', ?, ?, ?)",
  );
  insView.run("v:w", "work:main", "ent:repo:beacon", "WORK_VIEW_901", "art:work:beacon", "public_work");
  insView.run("v:s", "study:ai", "ent:topic:papers", "STUDY_VIEW_902", "art:study:paper", "standard");
  insView.run("v:p", "study:personal", "ent:proj:diary", "PRIVATE_VIEW_903", "art:priv:diary", "private_self");
}

describe("1. Fail-closed KB scope isolation", () => {
  it("scopeClause and entityScopeClause fail-closed to work_only on unrecognized/invalid scopes", () => {
    const workArt = scopeClause("a", "work_only");
    const workEnt = entityScopeClause("e", "work_only");

    assert.equal(scopeClause("a", "owner"), "1=1");
    assert.equal(scopeClause("a", "non_sensitive"), "(a.sensitivity != 'private_self')");
    assert.equal(entityScopeClause("e", "owner"), "1=1");
    assert.equal(entityScopeClause("e", "non_sensitive"), "(e.domain != 'study:personal')");

    const badScopes = ["", " ", "work-only", "workonly", "non-sensitive", "admin", "all", null, 42, {}];
    for (const bad of badScopes) {
      assert.equal(
        scopeClause("a", bad as unknown as AccessScope),
        workArt,
        `scopeClause must fail-closed to work_only for ${JSON.stringify(bad)}`,
      );
      assert.equal(
        entityScopeClause("e", bad as unknown as AccessScope),
        workEnt,
        `entityScopeClause must fail-closed to work_only for ${JSON.stringify(bad)}`,
      );
    }
  });

  it("resolveEffectiveScope and dispatchKbTool fail-closed to work_only on invalid ceiling or explicit args.scope", () => {
    // Valid narrowing still intact
    assert.equal(resolveEffectiveScope("owner"), "owner");
    assert.equal(resolveEffectiveScope("owner", "owner"), "owner");
    assert.equal(resolveEffectiveScope("owner", "non_sensitive"), "non_sensitive");
    assert.equal(resolveEffectiveScope("owner", "work_only"), "work_only");
    assert.equal(resolveEffectiveScope("non_sensitive"), "non_sensitive");
    assert.equal(resolveEffectiveScope("non_sensitive", "owner"), "non_sensitive");
    assert.equal(resolveEffectiveScope("non_sensitive", "work_only"), "work_only");
    assert.equal(resolveEffectiveScope("work_only", "owner"), "work_only");

    // Invalid ceiling fails closed to work_only
    for (const badCeiling of ["", "work-only", "admin", undefined, null]) {
      assert.equal(resolveEffectiveScope(badCeiling as unknown as AccessScope), "work_only");
      assert.equal(resolveEffectiveScope(badCeiling as unknown as AccessScope, "owner"), "work_only");
    }

    // Invalid explicit reqScope fails closed to work_only even under owner/non_sensitive ceiling
    for (const badReq of ["", " ", "work-only", "non-sensitive", "bogus", "public"]) {
      assert.equal(resolveEffectiveScope("owner", badReq), "work_only");
      assert.equal(resolveEffectiveScope("non_sensitive", badReq), "work_only");
    }

    const db = openDb(":memory:");
    try {
      seedScopedFixture(db);
      const bogus = "work-only" as unknown as AccessScope;

      // Direct query helpers with bogus or null scope must only expose work:* non-private rows
      for (const bad of [bogus, "" as unknown as AccessScope, null as unknown as AccessScope]) {
        const srch = searchKb(db, "FAILCLOSED_SHARED", { scope: bad });
        assert.deepEqual(srch.hits.map((h) => h.artifact_id), ["art:work:beacon"]);

        const ov = getOverview(db, bad);
        assert.deepEqual(ov.domains.map((d) => d.domain), ["work:main"]);

        const ents = listEntities(db, bad);
        assert.deepEqual(ents.map((e) => e.id), ["ent:repo:beacon"]);

        const rec = getRecentDocs(db, { days: 30, scope: bad });
        assert.deepEqual(rec.rows.map((r) => r.id), ["art:work:beacon"]);

        const people = getPeople(db, undefined, bad);
        assert.deepEqual(people.map((p) => p.id), ["ent:person:casey"]);

        assert.equal(getDocumentOutline(db, "art:priv:diary", bad).found, false);
        assert.equal(readChunk(db, "art:priv:diary", undefined, bad).fullDocTokens, 0);
        assert.equal(browseTarget(db, "study:personal", bad).artifacts.length, 0);
        assert.deepEqual(queryClaims(db, "", true, { scope: bad }).map((c) => c.domain), ["work:main"]);
        assert.deepEqual(queryViews(db, undefined, { scope: bad }).map((v) => v.domain), ["work:main"]);
        assert.deepEqual(getTimeline(db, { scope: bad }).items.map((e) => e.domain), ["work:main"]);
      }

      // dispatchKbTool with invalid opts.scope or invalid explicit args.scope (string, empty string, number)
      const r1 = dispatchKbTool(db, "kb_search", { query: "FAILCLOSED_SHARED" }, { scope: bogus, readOnly: true });
      assert.equal(r1.scope, "work_only");
      assert.equal(r1.hitCount, 1);
      assert.ok(!r1.text.includes("PRIVATE_TOKEN_903") && !r1.text.includes("STUDY_TOKEN_902") && !r1.text.includes("DM_TOKEN_904"));

      for (const badArgScope of ["work-only", "", 123, null]) {
        const r = dispatchKbTool(
          db,
          "kb_search",
          { query: "FAILCLOSED_SHARED", scope: badArgScope },
          { scope: "owner", readOnly: true },
        );
        assert.equal(r.scope, "work_only", `args.scope=${JSON.stringify(badArgScope)} must fail-closed to work_only`);
        assert.equal(r.hitCount, 1);
        assert.ok(!r.text.includes("PRIVATE_TOKEN_903") && !r.text.includes("STUDY_TOKEN_902"));
      }
    } finally {
      db.close();
    }
  });

  it("bridge mode requires an explicit valid scope and never defaults to owner", () => {
    assert.deepEqual(parseMcpCliOptions(["--bridge-mode", "--scope", "work_only"]), {
      bridgeMode: true,
      scope: "work_only",
    });
    assert.deepEqual(parseMcpCliOptions(["--scope=non_sensitive"]), {
      bridgeMode: false,
      scope: "non_sensitive",
    });
    assert.throws(() => parseMcpCliOptions(["--scope", "owner-ish"]), /Invalid --scope/);
    assert.throws(() => resolveMcpServerScope({ bridgeMode: true }), /requires an explicit/);
    assert.equal(resolveMcpServerScope({ bridgeMode: true, explicitScope: "work_only" }), "work_only");

    const prior = process.env.UNTREAD_KB_BRIDGE_STRICT;
    const priorScope = process.env.UNTREAD_KB_SCOPE;
    try {
      process.env.UNTREAD_KB_BRIDGE_STRICT = "1";
      process.env.UNTREAD_KB_SCOPE = "owner";
      assert.throws(() => resolveMcpServerScope({}), /requires an explicit/);
    } finally {
      if (prior === undefined) delete process.env.UNTREAD_KB_BRIDGE_STRICT;
      else process.env.UNTREAD_KB_BRIDGE_STRICT = prior;
      if (priorScope === undefined) delete process.env.UNTREAD_KB_SCOPE;
      else process.env.UNTREAD_KB_SCOPE = priorScope;
    }
  });

  it("resolveMcpEnvScope and MCP CLI process fail-closed to work_only on invalid UNTREAD_KB_SCOPE", async () => {
    assert.equal(resolveMcpEnvScope(undefined), "owner");
    assert.equal(resolveMcpEnvScope("owner"), "owner");
    assert.equal(resolveMcpEnvScope("non_sensitive"), "non_sensitive");
    assert.equal(resolveMcpEnvScope("work_only"), "work_only");
    assert.equal(resolveMcpEnvScope(" work_only "), "work_only");

    for (const bad of ["", "   ", "work-only", "nonsensitive", "admin", "all"]) {
      assert.equal(resolveMcpEnvScope(bad), "work_only", `UNTREAD_KB_SCOPE=${JSON.stringify(bad)} must fail-closed`);
    }

    // End-to-end stdio MCP verification with typo UNTREAD_KB_SCOPE=work-only
    const dir = makeTempDir("kb-mcp-scope-");
    const dbPath = join(dir, "kb.sqlite");
    const cfgPath = join(dir, "kb.json");
    const db = openDb(dbPath);
    seedScopedFixture(db);
    db.close();

    const cfg: KbConfig = {
      dbPath,
      snapshotHtmlPath: join(dir, "snap.html"),
      mcpLogPath: join(dir, "mcp.jsonl"),
      sessionLookbackDays: 30,
      maxFileBytes: 5_000_000,
      excludePatterns: [],
      repoRoots: [],
      wikiMounts: [],
      agentLogSources: [],
    };
    writeFileSync(cfgPath, JSON.stringify(cfg), "utf8");

    const reply = await new Promise<string>((resolve, reject) => {
      const child = spawn(process.execPath, [KB_CLI_PATH, "--config", cfgPath, "mcp"], {
        env: { ...process.env, UNTREAD_KB_SCOPE: "work-only" },
        stdio: ["pipe", "pipe", "pipe"],
      });
      let stdout = "";
      child.stdout.on("data", (c: Buffer) => {
        stdout += c.toString("utf8");
        if (stdout.includes('"id":2')) child.stdin.end();
      });
      child.once("error", reject);
      child.once("close", () => resolve(stdout));
      child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: {} }) + "\n");
      child.stdin.write(
        JSON.stringify({
          jsonrpc: "2.0",
          id: 2,
          method: "tools/call",
          params: { name: "kb_search", arguments: { query: "FAILCLOSED_SHARED" } },
        }) + "\n",
      );
    });

    assert.ok(reply.includes("权限域: work_only"), `expected work_only in MCP output, got:\n${reply}`);
    assert.ok(reply.includes("WORK_TOKEN_901"));
    assert.ok(!reply.includes("STUDY_TOKEN_902"));
    assert.ok(!reply.includes("PRIVATE_TOKEN_903"));
    assert.ok(!reply.includes("DM_TOKEN_904"));
  });
});

describe("2. Hygiene Gate H5 genuine invariants & empty-sample honesty", () => {
  it("marks H1, H5, and H6 as skipped (not falsely passed) when 0 relevant samples exist", () => {
    const db = openDb(":memory:");
    try {
      // Only a single work:* artifact, zero non-work/private artifacts, zero probes, zero feishu rows
      db.prepare(`
        INSERT INTO artifacts(id, kind, category, domain, mount_id, uri, title, summary, mtime, bytes, parsed_chars, sensitivity)
        VALUES ('art:work:only', 'markdown', 'repo_doc', 'work:main', 'm', '/tmp/a.md', 'Work Only Doc', 'ok', 1000, 100, 100, 'public_work')
      `).run();

      const rep = runHygieneGate(db);
      const byId = new Map(rep.checks.map((c) => [c.id, c]));

      for (const id of ["H1", "H5", "H6"]) {
        const chk = byId.get(id)!;
        assert.equal(chk.skipped, true, `${id} must be marked skipped when 0 samples exist`);
        assert.equal(chk.passed, false, `${id} must not claim passed:true when skipped`);
        assert.equal(chk.violations, 0);
        assert.match(chk.detail, /skipped/i);
      }
      assert.equal(rep.skipped, 3);
      assert.equal(rep.failed, 0);
      assert.equal(rep.allPassed, false);
    } finally {
      db.close();
    }
  });

  it("H5 catches genuine misrouted private_self in work:* and unprotected study:personal rows (no P AND NOT P)", () => {
    const db = openDb(":memory:");
    try {
      // Case A: Non-DM private_self artifact misrouted directly into work:main (without human override)
      db.prepare(`
        INSERT INTO artifacts(id, kind, category, domain, mount_id, uri, title, summary, mtime, bytes, parsed_chars, sensitivity)
        VALUES ('art:bad:misrouted', 'markdown', 'wiki_note', 'work:main', 'm', '/tmp/p.md', 'Misrouted Secret Note', 'secret', 1000, 100, 100, 'private_self')
      `).run();

      const repA = runHygieneGate(db);
      const h5A = repA.checks.find((c) => c.id === "H5")!;
      assert.equal(h5A.passed, false);
      assert.equal(h5A.skipped, false);
      assert.ok(h5A.violations >= 1);
      assert.match(h5A.detail, /misrouted_private/);

      // Case B: study:personal artifact mistakenly marked public_work
      db.exec("DELETE FROM artifacts;");
      db.prepare(`
        INSERT INTO artifacts(id, kind, category, domain, mount_id, uri, title, summary, mtime, bytes, parsed_chars, sensitivity)
        VALUES ('art:bad:personal', 'markdown', 'wiki_note', 'study:personal', 'm', '/tmp/d.md', 'Unprotected Personal Diary', 'diary', 1000, 100, 100, 'public_work')
      `).run();

      const repB = runHygieneGate(db);
      const h5B = repB.checks.find((c) => c.id === "H5")!;
      assert.equal(h5B.passed, false);
      assert.equal(h5B.skipped, false);
      assert.ok(h5B.violations >= 1);
      assert.match(h5B.detail, /unprotected_personal_artifacts/);
    } finally {
      db.close();
    }
  });
});

describe("3. Resilient JSON parsing on corrupted DB rows", () => {
  it("corrupted aliases_json, meta_json, headings_json, and meta rows never abort searchKb, getPeople, readChunk, mergeEntities, or buildSnapshotPayload", () => {
    const db = openDb(":memory:");
    try {
      seedScopedFixture(db);
      // Corrupt JSON columns on several rows while keeping valid sibling rows
      db.prepare(
        "INSERT INTO entities(id, kind, domain, name, summary, aliases_json, meta_json) VALUES ('ent:repo:corrupt', 'repo', 'work:main', 'Corrupt Repo', 'broken json', '{not-json', '[not-obj]')",
      ).run();
      db.prepare(
        "INSERT INTO entities(id, kind, domain, name, summary, aliases_json, meta_json) VALUES ('ent:person:corrupt', 'person', 'work:main', 'Corrupt Person', 'broken meta', 'null', '{bad-meta')",
      ).run();
      db.prepare("UPDATE artifacts SET headings_json = '{bad-headings' WHERE id = 'art:work:beacon'").run();
      db.prepare("INSERT OR REPLACE INTO meta(key, val) VALUES ('last_stats', '{bad'), ('online_sources_status', '{bad')").run();

      const srch = searchKb(db, "Beacon WORK_TOKEN_901", { scope: "work_only" });
      assert.equal(srch.hits.length, 1);
      assert.equal(srch.hits[0]?.artifact_id, "art:work:beacon");

      const people = getPeople(db, undefined, "work_only");
      assert.equal(people.length, 2);
      const corruptPerson = people.find((p) => p.id === "ent:person:corrupt")!;
      assert.deepEqual(corruptPerson.meta, {});
      const validPerson = people.find((p) => p.id === "ent:person:casey")!;
      assert.deepEqual(validPerson.meta, { role: "eng" });

      const listed = listEntities(db, "work_only");
      assert.deepEqual(listed.find((e) => e.id === "ent:repo:corrupt")?.aliases, []);

      const ch = readChunk(db, "art:work:beacon", undefined, "work_only");
      assert.deepEqual(ch.outline, []);
      assert.ok(ch.markdown.includes("WORK_TOKEN_901"));

      const full = getFullDocument(db, "art:work:beacon");
      assert.deepEqual(full?.headings, []);

      const aliasRes = addEntityAlias(db, "ent:repo:corrupt", "RecoveredAlias");
      assert.equal(aliasRes.ok, true);
      assert.deepEqual(aliasRes.aliases, ["RecoveredAlias"]);

      const mergeRes = mergeEntities(db, "ent:person:corrupt", "ent:person:casey");
      assert.equal(mergeRes.ok, true);

      const snap = buildSnapshotPayload(db);
      assert.deepEqual(snap.stats, {});
      assert.deepEqual(snap.onlineSourcesStatus, []);
      assert.equal(db.isTransaction, false);
    } finally {
      db.close();
    }
  });
});

describe("4. Watcher dirty rerun (liveness when files change during ingest)", () => {
  it("re-triggers ingest in finally when a file change arrives while running === true, and stops cleanly on close()", async () => {
    const root = makeTempDir("kb-watch-rerun-");
    const docsDir = join(root, "docs");
    const dataDir = join(root, "data");
    mkdirSync(docsDir, { recursive: true });
    mkdirSync(dataDir, { recursive: true });

    const cfg: KbConfig = {
      dbPath: join(dataDir, "kb.sqlite"),
      snapshotHtmlPath: join(dataDir, "snap.html"),
      mcpLogPath: join(dataDir, "mcp.jsonl"),
      wikiViewDir: join(dataDir, "wiki-view"),
      watchDirs: [docsDir],
      sessionLookbackDays: 30,
      maxFileBytes: 5_000_000,
      excludePatterns: [],
      routingRules: { defaultWorkDomain: "work:main" },
      repoRoots: [],
      wikiMounts: [{ id: "docs", path: docsDir, defaultDomain: "work:main", category: "wiki_note" }],
      agentLogSources: [],
      onlineSources: [],
    };

    const db = openDb(cfg.dbPath);
    let runCount = 0;
    let firstStarted!: () => void;
    let releaseFirst!: () => void;
    let secondFinished!: () => void;
    const firstStartedP = new Promise<void>((r) => { firstStarted = r; });
    const firstGate = new Promise<void>((r) => { releaseFirst = r; });
    const secondFinishedP = new Promise<void>((r) => { secondFinished = r; });

    const watcher = startLocalWatchers(
      db,
      cfg,
      root,
      undefined,
      undefined,
      undefined,
      {
        debounceMs: 30,
        runIngestFn: async (d, c, r, opts) => {
          runCount++;
          const myRun = runCount;
          if (myRun === 1) {
            firstStarted();
            await firstGate;
          }
          const st = await runIngest(d, c, r, opts);
          if (myRun === 2) secondFinished();
          return st;
        },
      },
    );

    try {
      assert.equal(watcher.watchedCount, 1);
      writeFileSync(join(docsDir, "first.md"), "# First\nWATCH_FIRST_TOKEN_1\n", "utf8");
      await firstStartedP;

      // While run #1 is still in-flight (running === true), write second.md and wait past debounceMs
      writeFileSync(join(docsDir, "second.md"), "# Second\nWATCH_SECOND_TOKEN_2\n", "utf8");
      await new Promise((r) => setTimeout(r, 80));
      assert.equal(runCount, 1, "run #2 must not overlap run #1");

      // Release run #1 -> finally MUST detect pendingRerun / changedFiles and trigger run #2 immediately
      releaseFirst();
      await Promise.race([
        secondFinishedP,
        new Promise((_, rej) => setTimeout(() => rej(new Error("watcher dropped dirty rerun for second.md")), 4000)),
      ]);

      assert.ok(runCount >= 2, `expected >= 2 runs, got ${runCount}`);
      assert.equal(searchKb(db, "WATCH_SECOND_TOKEN_2", { scope: "work_only" }).hits.length, 1);
    } finally {
      watcher.close();
      db.close();
    }
  });

  it("does not trigger a pending rerun after close() is called mid-ingest", async () => {
    const root = makeTempDir("kb-watch-close-");
    const docsDir = join(root, "docs");
    const dataDir = join(root, "data");
    mkdirSync(docsDir, { recursive: true });
    mkdirSync(dataDir, { recursive: true });

    const cfg: KbConfig = {
      dbPath: join(dataDir, "kb.sqlite"),
      snapshotHtmlPath: join(dataDir, "snap.html"),
      mcpLogPath: join(dataDir, "mcp.jsonl"),
      wikiViewDir: join(dataDir, "wiki-view"),
      watchDirs: [docsDir],
      sessionLookbackDays: 30,
      maxFileBytes: 5_000_000,
      excludePatterns: [],
      routingRules: { defaultWorkDomain: "work:main" },
      repoRoots: [],
      wikiMounts: [{ id: "docs", path: docsDir, defaultDomain: "work:main", category: "wiki_note" }],
      agentLogSources: [],
      onlineSources: [],
    };

    const db = openDb(cfg.dbPath);
    let runCount = 0;
    let firstStarted!: () => void;
    let releaseFirst!: () => void;
    const firstStartedP = new Promise<void>((r) => { firstStarted = r; });
    const firstGate = new Promise<void>((r) => { releaseFirst = r; });

    const watcher = startLocalWatchers(db, cfg, root, undefined, undefined, undefined, {
      debounceMs: 25,
      runIngestFn: async (d, c, r, opts) => {
        runCount++;
        if (runCount === 1) {
          firstStarted();
          await firstGate;
        }
        return runIngest(d, c, r, opts);
      },
    });

    try {
      writeFileSync(join(docsDir, "a.md"), "# A\nCLOSE_TEST_A\n", "utf8");
      await firstStartedP;
      writeFileSync(join(docsDir, "b.md"), "# B\nCLOSE_TEST_B\n", "utf8");
      await new Promise((r) => setTimeout(r, 50));
      watcher.close();
      releaseFirst();
      await new Promise((r) => setTimeout(r, 120));
      assert.equal(runCount, 1, "closed watcher must not start a follow-up rerun");
    } finally {
      watcher.close();
      db.close();
    }
  });
});

describe("5. SQLite tx boundaries, atomic finishRun(), shared-connection mutex & conditional syncSensitivityByDomain", () => {
  it("ingest does not hold SQLite tx across async online fetch, commits finishRun atomically, and rolls back rows + meta together on error", async () => {
    const root = makeTempDir("kb-ingest-tx-");
    const docsDir = join(root, "docs");
    const dataDir = join(root, "data");
    mkdirSync(docsDir, { recursive: true });
    mkdirSync(dataDir, { recursive: true });
    writeFileSync(join(docsDir, "guide.md"), "# Guide\nTX_TEST_LOCAL_DOC\n", "utf8");

    const slowPlugin = join(root, "slow-online.mjs");
    writeFileSync(
      slowPlugin,
      [
        `await new Promise((r) => setTimeout(r, 180));`,
        `process.stdout.write(JSON.stringify({`,
        `  id: "slow-1", kind: "markdown", domain: "work:main", sensitivity: "public_work",`,
        `  title: "Slow Online Doc", summary: "fetched asynchronously", text: "TX_TEST_ONLINE_DOC", ts: Date.now()`,
        `}) + "\\n");`,
      ].join("\n"),
      "utf8",
    );

    const cfgPath = join(root, "kb.json");
    const cfg: KbConfig = {
      dbPath: join(dataDir, "kb.sqlite"),
      snapshotHtmlPath: join(dataDir, "snap.html"),
      mcpLogPath: join(dataDir, "mcp.jsonl"),
      wikiViewDir: join(dataDir, "wiki-view"),
      sessionLookbackDays: 30,
      maxFileBytes: 5_000_000,
      excludePatterns: [],
      routingRules: { defaultWorkDomain: "work:main" },
      repoRoots: [],
      wikiMounts: [{ id: "docs", path: docsDir, defaultDomain: "work:main", category: "wiki_note" }],
      agentLogSources: [],
      onlineSources: [{ id: "slow", name: "Slow", script: slowPlugin, enabled: true, timeoutMs: 5000 }],
    };
    writeFileSync(cfgPath, JSON.stringify(cfg), "utf8");

    const opened = openKb(cfgPath);
    try {
      const ingestP = runIngest(opened.db, opened.cfg, opened.kbRoot);

      // While online plugin is sleeping (180ms), SQLite must NOT hold an open transaction on opened.db
      await new Promise((r) => setTimeout(r, 40));
      assert.equal(opened.db.isTransaction, false, "runIngest must NOT hold BEGIN across async online plugin fetch");

      // Concurrent write on the SAME db connection via withDbWriteLock succeeds immediately without nested tx error
      const ov = await withDbWriteLock(opened.db, () =>
        saveHumanOverride(opened.db, {
          targetKey: "doc:art:docs:guide.md",
          targetKind: "artifact",
          verdict: "ok",
          note: "concurrent override during online fetch",
        }),
      );
      assert.equal(ov.ok, true);

      const st = await ingestP;
      assert.equal(opened.db.isTransaction, false);
      assert.equal(st.artifacts, 2);
      assert.equal(st.onlineSourcesIndexed, 1);

      const lastStatsRaw = (opened.db.prepare("SELECT val FROM meta WHERE key = 'last_stats'").get() as { val: string }).val;
      assert.equal((JSON.parse(lastStatsRaw) as { artifacts: number }).artifacts, 2);

      // Atomicity check: force meta write in finishRun() to abort -> newly added local file MUST roll back too!
      writeFileSync(join(docsDir, "atomic-rollback.md"), "# Atomic Rollback\nSHOULD_ROLLBACK_TOKEN\n", "utf8");
      opened.db.exec(`
        CREATE TEMP TRIGGER fail_meta_write BEFORE INSERT ON meta
        WHEN NEW.key = 'last_stats'
        BEGIN
          SELECT RAISE(ABORT, 'simulated meta failure');
        END;
      `);
      await assert.rejects(
        () => runIngest(opened.db, opened.cfg, opened.kbRoot, { skipOnline: true }),
        /simulated meta failure/,
      );
      assert.equal(opened.db.isTransaction, false);
      const rolledBack = opened.db
        .prepare("SELECT id FROM artifacts WHERE id = 'art:docs:atomic-rollback.md'")
        .get();
      assert.equal(rolledBack, undefined, "indexed rows must roll back atomically when finishRun() meta write fails");
    } finally {
      opened.close();
    }
  });

  it("server.ts serializes concurrent /api/reingest, /api/override, /api/entity/merge, and /api/snapshot without nested transaction errors", async () => {
    const root = makeTempDir("kb-srv-conc-");
    const docsDir = join(root, "docs");
    const dataDir = join(root, "data");
    mkdirSync(docsDir, { recursive: true });
    mkdirSync(dataDir, { recursive: true });
    writeFileSync(join(docsDir, "doc.md"), "# Concurrent Server Doc\nSERVER_CONC_TOKEN\n", "utf8");

    const tplPath = join(root, "tpl.html");
    writeFileSync(tplPath, "<html><script>const D = /*__EMBEDDED_SNAPSHOT__*/null;</script></html>", "utf8");

    const delayPlugin = join(root, "delay.mjs");
    writeFileSync(
      delayPlugin,
      `await new Promise((r) => setTimeout(r, 80));\nprocess.stdout.write(JSON.stringify({ id: "p1", title: "Online P1", domain: "work:main", sensitivity: "public_work", text: "P1 body", ts: Date.now() }) + "\\n");\n`,
      "utf8",
    );

    const cfg: KbConfig = {
      dbPath: join(dataDir, "kb.sqlite"),
      snapshotHtmlPath: join(dataDir, "snap.html"),
      mcpLogPath: join(dataDir, "mcp.jsonl"),
      wikiViewDir: join(dataDir, "wiki-view"),
      sessionLookbackDays: 30,
      maxFileBytes: 5_000_000,
      excludePatterns: [],
      seedEntities: [
        { id: "ent:topic:src", kind: "topic", domain: "work:main", name: "SourceTopic", summary: "s" },
        { id: "ent:topic:dst", kind: "topic", domain: "work:main", name: "DestTopic", summary: "d" },
      ],
      routingRules: { defaultWorkDomain: "work:main" },
      repoRoots: [],
      wikiMounts: [{ id: "docs", path: docsDir, defaultDomain: "work:main", category: "wiki_note" }],
      agentLogSources: [],
      onlineSources: [{ id: "delay", name: "Delay", script: delayPlugin, enabled: true, timeoutMs: 5000 }],
    };

    const db = openDb(cfg.dbPath);
    await runIngest(db, cfg, root, { skipOnline: true });

    const server = startInspectorServer(db, tplPath, 0, { cfg, rootDir: root, snapshotOut: cfg.snapshotHtmlPath });
    await new Promise<void>((resolve) => {
      if (server.listening) resolve();
      else server.once("listening", () => resolve());
    });

    try {
      const port = (server.address() as AddressInfo).port;
      const base = `http://127.0.0.1:${port}`;
      const postJson = async (path: string, body: unknown) => {
        const r = await fetch(`${base}${path}`, {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            Authorization: `Bearer ${server.writeToken}`,
          },
          body: JSON.stringify(body),
        });
        return { status: r.status, body: (await r.json()) as Record<string, unknown> };
      };
      const getJson = async (path: string) => {
        const r = await fetch(`${base}${path}`);
        return { status: r.status, body: (await r.json()) as Record<string, unknown> };
      };

      // Launch overlapping reingests, overrides, entity merge, snapshot reads, and direct runIngest on the SAME db
      const results = await Promise.all([
        postJson("/api/reingest", {}),
        postJson("/api/reingest", {}),
        runIngest(db, cfg, root, { skipOnline: true }),
        postJson("/api/override", { target_key: "doc:art:docs:doc.md", target_kind: "artifact", verdict: "ok", note: "n1" }),
        postJson("/api/override", { target_key: "doc:art:docs:doc.md", target_kind: "artifact", verdict: "ok", note: "n2" }),
        postJson("/api/entity/merge", { source_id: "ent:topic:src", target_id: "ent:topic:dst" }),
        getJson("/api/snapshot"),
        getJson("/api/snapshot"),
      ]);

      const [re1, re2, directStats, ov1, ov2, mergeRes, snap1, snap2] = results;
      assert.equal(re1.status, 200, JSON.stringify(re1));
      assert.equal(re2.status, 200, JSON.stringify(re2));
      assert.ok(directStats.artifacts >= 1);
      assert.equal(ov1.status, 200, JSON.stringify(ov1));
      assert.equal(ov2.status, 200, JSON.stringify(ov2));
      assert.equal(mergeRes.status, 200, JSON.stringify(mergeRes));
      assert.equal(snap1.status, 200);
      assert.equal(snap2.status, 200);
      assert.equal(db.isTransaction, false);
    } finally {
      await new Promise<void>((resolve) => server.close(() => resolve()));
      db.close();
    }
  });

  it("syncSensitivityByDomain executes 0 UPDATEs when clean, fixes misaligned rows once, and skips writes on read-only DBs", () => {
    const dir = makeTempDir("kb-db-sync-");
    const dbPath = join(dir, "kb.sqlite");
    const db = openDb(dbPath);
    try {
      db.prepare(`
        INSERT INTO artifacts(id, kind, category, domain, mount_id, uri, title, summary, mtime, bytes, parsed_chars, sensitivity)
        VALUES ('a1', 'markdown', 'repo_doc', 'work:main', 'm', '/tmp/a1.md', 'Clean Work', 's', 1000, 10, 10, 'public_work')
      `).run();

      // Clean DB: needsSensitivitySync is false and syncSensitivityByDomain performs 0 writes
      assert.equal(needsSensitivitySync(db), false);
      let updateCalls = 0;
      db.setAuthorizer((actionCode) => {
        if (actionCode === 23) updateCalls++; // SQLITE_UPDATE = 23
        return 0; // SQLITE_OK
      });
      assert.equal(syncSensitivityByDomain(db), false);
      assert.equal(updateCalls, 0, "syncSensitivityByDomain must run 0 UPDATEs when all rows are already aligned");

      // Insert a misaligned feishu_dm marked public_work -> syncSensitivityByDomain fixes it once
      db.setAuthorizer(null);
      db.prepare(`
        INSERT INTO artifacts(id, kind, category, domain, mount_id, uri, title, summary, mtime, bytes, parsed_chars, sensitivity)
        VALUES ('dm1', 'feishu_dm', 'online_source', 'work:main', 'm', 'feishu://dm/1', 'DM', 's', 1000, 10, 10, 'public_work')
      `).run();
      assert.equal(needsSensitivitySync(db), true);
      assert.equal(syncSensitivityByDomain(db), true);
      const fixed = db.prepare("SELECT sensitivity FROM artifacts WHERE id = 'dm1'").get() as { sensitivity: string };
      assert.equal(fixed.sensitivity, "private_self");

      // Subsequent openDb / syncSensitivityByDomain executes 0 UPDATEs
      assert.equal(needsSensitivitySync(db), false);
      assert.equal(syncSensitivityByDomain(db), false);
    } finally {
      db.close();
    }

    // Read-only DB handles (both openDb(..., { readOnly: true }) and raw readOnly DatabaseSync) never throw on sync/initSchema
    const ro1 = openDb(dbPath, { readOnly: true });
    try {
      assert.equal(syncSensitivityByDomain(ro1), false);
      assert.doesNotThrow(() => initSchema(ro1));
    } finally {
      ro1.close();
    }

    // Even if a misaligned row exists on disk, read-only handle skips writes cleanly without throwing
    const rw = new DatabaseSync(dbPath);
    rw.prepare("UPDATE artifacts SET sensitivity = 'standard' WHERE id = 'a1'").run();
    rw.close();

    const ro2 = new DatabaseSync(dbPath, { readOnly: true });
    try {
      assert.equal(needsSensitivitySync(ro2), true);
      assert.equal(syncSensitivityByDomain(ro2), false);
    } finally {
      ro2.close();
    }
  });

  it("server.ts rejects cross-origin/DNS-rebinding requests (403, no ACAO:*), disables /api/open (404, zero exec), and enforces Bearer token on writes", async () => {
    const serverSrc = readFileSync(fileURLToPath(new URL("../src/server.ts", import.meta.url)), "utf8");
    assert.equal(serverSrc.includes("node:child_process"), false, "server.ts must not import child_process");
    assert.equal(/\bexecFile\b/.test(serverSrc), false, "server.ts must not execute host commands");
    assert.equal(
      serverSrc.includes('setHeader("Access-Control-Allow-Origin"'),
      false,
      "server.ts must never emit Access-Control-Allow-Origin headers",
    );

    const root = makeTempDir("kb-srv-sec-");
    const dataDir = join(root, "data");
    mkdirSync(dataDir, { recursive: true });
    const tplPath = join(root, "tpl.html");
    writeFileSync(
      tplPath,
      '<html><script>const D = /*__EMBEDDED_SNAPSHOT__*/null; const T = /*__LIVE_WRITE_TOKEN__*/"";</script></html>',
      "utf8",
    );

    const cfg: KbConfig = {
      dbPath: join(dataDir, "kb.sqlite"),
      snapshotHtmlPath: join(dataDir, "snap.html"),
      mcpLogPath: join(dataDir, "mcp.jsonl"),
      wikiViewDir: join(dataDir, "wiki-view"),
      sessionLookbackDays: 30,
      maxFileBytes: 5_000_000,
      excludePatterns: [],
      seedEntities: [],
      routingRules: { defaultWorkDomain: "work:main" },
      repoRoots: [],
      wikiMounts: [],
      agentLogSources: [],
      onlineSources: [],
    };

    const db = openDb(cfg.dbPath);
    db.prepare(`
      INSERT INTO artifacts(id, kind, category, domain, mount_id, uri, title, summary, mtime, bytes, parsed_chars, sensitivity)
      VALUES ('art:sec:1', 'markdown', 'repo_doc', 'work:main', 'm', '/tmp/nonexistent-sec-doc.md', 'Sec Doc', 's', 1000, 10, 10, 'public_work')
    `).run();
    db.prepare(`
      INSERT INTO claims(claim_key, domain, topic, text, status, doc_date, sensitivity)
      VALUES
        ('ck:1', 'work:main', 'Auth', 'Active claim', 'active', '2026-12-01', 'public_work'),
        ('ck:2', 'work:main', 'Auth', 'Disputed claim', 'disputed', '2026-12-02', 'public_work'),
        ('ck:3', 'work:main', 'Auth', 'Rejected claim', 'rejected', '2026-12-03', 'public_work')
    `).run();

    const server = startInspectorServer(db, tplPath, 0, { cfg, rootDir: root, snapshotOut: cfg.snapshotHtmlPath });
    await new Promise<void>((resolve) => {
      if (server.listening) resolve();
      else server.once("listening", () => resolve());
    });

    try {
      const port = (server.address() as AddressInfo).port;
      const base = `http://127.0.0.1:${port}`;
      assert.ok(server.writeToken.length >= 32, "server must mint a non-trivial random write token");

      // (a) Cross-origin requests rejected with 403 and ZERO Access-Control-Allow-Origin header
      for (const badOrigin of [
        "https://evil.example",
        "http://evil.example:7842",
        "http://127.0.0.1:3000",
        "http://127.0.0.1.evil.example:" + port,
        "null",
      ]) {
        const res = await fetch(`${base}/api/snapshot`, { headers: { Origin: badOrigin } });
        assert.equal(res.status, 403, `Origin ${badOrigin} must be rejected with 403`);
        assert.equal(res.headers.get("access-control-allow-origin"), null);
      }

      // Preflight OPTIONS from cross-origin also rejected with 403 and no ACAO
      const optEvil = await fetch(`${base}/api/snapshot`, {
        method: "OPTIONS",
        headers: { Origin: "https://evil.example" },
      });
      assert.equal(optEvil.status, 403);
      assert.equal(optEvil.headers.get("access-control-allow-origin"), null);

      // Cross-site Sec-Fetch-Site rejected with 403 even without Origin
      const crossSite = await fetch(`${base}/api/snapshot`, {
        headers: { "Sec-Fetch-Site": "cross-site" },
      });
      assert.equal(crossSite.status, 403);
      assert.equal(crossSite.headers.get("access-control-allow-origin"), null);

      // DNS rebinding Host header rejected with 403
      const rebind = await new Promise<{ status: number; acao: string | undefined }>((resolve, reject) => {
        const req = http.request(
          {
            host: "127.0.0.1",
            port,
            path: "/api/snapshot",
            method: "GET",
            headers: { Host: `evil.example:${port}` },
          },
          (res) => {
            res.resume();
            res.once("end", () =>
              resolve({ status: res.statusCode ?? 0, acao: res.headers["access-control-allow-origin"] }),
            );
          },
        );
        req.once("error", reject);
        req.end();
      });
      assert.equal(rebind.status, 403);
      assert.equal(rebind.acao, undefined);

      // Legitimate same-origin loopback GET succeeds with no ACAO:* and strict security headers
      const okSnap = await fetch(`${base}/api/snapshot`, { headers: { Origin: base } });
      assert.equal(okSnap.status, 200);
      assert.equal(okSnap.headers.get("access-control-allow-origin"), null);
      assert.equal(okSnap.headers.get("x-frame-options"), "DENY");
      assert.equal(okSnap.headers.get("cache-control"), "no-store");

      // (b) /api/open is permanently disabled (404 on loopback, 403 on cross-origin)
      const openPost = await fetch(`${base}/api/open`, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          Authorization: `Bearer ${server.writeToken}`,
        },
        body: JSON.stringify({ artifact_id: "art:sec:1", reveal: false }),
      });
      assert.equal(openPost.status, 404);
      assert.equal(openPost.headers.get("access-control-allow-origin"), null);
      assert.equal(((await openPost.json()) as { ok?: boolean }).ok, false);

      const openGet = await fetch(`${base}/api/open`);
      assert.equal(openGet.status, 404);

      const openCross = await fetch(`${base}/api/open`, {
        method: "POST",
        headers: { Origin: "https://evil.example", "Content-Type": "application/json" },
        body: JSON.stringify({ artifact_id: "art:sec:1" }),
      });
      assert.equal(openCross.status, 403);
      assert.equal(openCross.headers.get("access-control-allow-origin"), null);

      // Write endpoints reject missing or invalid Bearer token with 401
      for (const [ep, payload] of [
        ["/api/override", { target_key: "doc:art:sec:1", target_kind: "artifact", verdict: "ok" }],
        ["/api/entity/alias", { entity_id: "ent:1", alias: "a" }],
        ["/api/entity/merge", { source_id: "ent:1", target_id: "ent:2" }],
        ["/api/reingest", {}],
      ] as const) {
        const noAuth = await fetch(`${base}${ep}`, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(payload),
        });
        assert.equal(noAuth.status, 401, `${ep} without Bearer token must return 401`);

        const badAuth = await fetch(`${base}${ep}`, {
          method: "POST",
          headers: { "Content-Type": "application/json", Authorization: "Bearer wrong-token" },
          body: JSON.stringify(payload),
        });
        assert.equal(badAuth.status, 401, `${ep} with wrong Bearer token must return 401`);
      }

      // Valid Bearer token succeeds on write endpoint
      const okOverride = await fetch(`${base}/api/override`, {
        method: "POST",
        headers: { "Content-Type": "application/json", Authorization: `Bearer ${server.writeToken}` },
        body: JSON.stringify({ target_key: "doc:art:sec:1", target_kind: "artifact", verdict: "ok", note: "verified" }),
      });
      assert.equal(okOverride.status, 200);

      // Live root HTML injects write token, while standalone exported HTML never leaks write token
      const liveHtml = await (await fetch(`${base}/`)).text();
      assert.ok(liveHtml.includes(server.writeToken));
      exportStandaloneHtml(db, tplPath, cfg.snapshotHtmlPath, cfg);
      const staticHtml = readFileSync(cfg.snapshotHtmlPath, "utf8");
      assert.equal(staticHtml.includes(server.writeToken), false, "standalone snapshot must never embed writeToken");

      // /api/claims?status=all returns all claim statuses instead of 0
      const allClaims = (await (await fetch(`${base}/api/claims?status=all`)).json()) as Array<{ status: string }>;
      assert.equal(allClaims.length, 3);
    } finally {
      await new Promise<void>((resolve) => server.close(() => resolve()));
      db.close();
    }
  });
});
